import { join } from "node:path";
import { describe, expect, test } from "bun:test";
import { DISPATCH_CONFIDENCE, NAME_CONFIDENCE, TYPED_CONFIDENCE } from "../src/lang/syntax.ts";
import type { EdgeFact } from "../src/model.ts";
import { CallGraph } from "../src/slice/graph.ts";
import { openDatabase } from "../src/store/db.ts";
import { indexAt } from "./helpers.ts";

const store = openDatabase(":memory:");
await indexAt(join(import.meta.dir, "fixtures", "typed"), store);
const graph = new CallGraph(store);
const calls = (from: string) =>
  store
    .edgesFrom(from)
    .filter((e) => e.kind === "calls")
    .map((e: EdgeFact) => [e.toId, e.provenance.source, e.provenance.confidence]);

const J = "java/src/main/java/com/typed/";

describe("scope- and type-aware call resolution", () => {
  test("a call through a typed local, field, parameter or receiver links only to that class's method", () => {
    const expected: [string, string][] = [
      [`${J}Service.java#Service.viaLocal`, `${J}EmailNotifier.java#EmailNotifier.close`],
      [`${J}Service.java#Service.viaField`, `${J}SmsNotifier.java#SmsNotifier.close`],
      ["go/main.go#viaLocal", "go/notify/notify.go#Email.Close"],
      ["go/main.go#App.viaReceiver", "go/notify/notify.go#Sms.Close"],
      ["py/svc/service.py#Service.via_local", "py/svc/notify.py#Email.close"],
      ["py/svc/service.py#Service.via_field", "py/svc/notify.py#Sms.close"],
      ["py/svc/service.py#Service.via_param", "py/svc/notify.py#Email.close"],
      ["cs/Typed/Service.cs#Service.ViaLocal", "cs/Typed/Notify.cs#Email.Close"],
      ["cs/Typed/Service.cs#Service.ViaField", "cs/Typed/Notify.cs#Sms.Close"],
    ];
    for (const [from, to] of expected) expect([from, calls(from)]).toEqual([from, [[to, "scope", TYPED_CONFIDENCE]]]);
  });

  test("an interface call dispatches to both implementations at the dispatch confidence", () => {
    const cases: [string, string[]][] = [
      [`${J}Service.java#Service.viaInterface`, [`${J}EmailNotifier.java#EmailNotifier.send`, `${J}SmsNotifier.java#SmsNotifier.send`]],
      ["go/main.go#App.viaInterface", ["go/notify/notify.go#Email.Send", "go/notify/notify.go#Sms.Send"]],
      ["py/svc/service.py#Service.via_interface", ["py/svc/notify.py#Email.send", "py/svc/notify.py#Sms.send"]],
      ["cs/Typed/Service.cs#Service.ViaInterface", ["cs/Typed/Notify.cs#Email.Send", "cs/Typed/Notify.cs#Sms.Send"]],
    ];
    for (const [from, impls] of cases) {
      const reached = graph
        .neighbors(from, "callees")
        .filter((n) => n.dispatch)
        .map((n) => [n.id, n.edge.provenance.source, n.edge.provenance.confidence]);
      expect([from, reached]).toEqual([from, impls.map((id) => [id, "scope", DISPATCH_CONFIDENCE])]);
    }
  });

  test("an untyped call with several same-name candidates is unresolved, not a fan-out", () => {
    for (const [from, name] of [
      [`${J}Service.java#Service.untyped`, "close"],
      ["go/main.go#untyped", "Close"],
      ["py/svc/service.py#untyped", "close"],
      ["cs/Typed/Service.cs#Service.Untyped", "Close"],
    ]) {
      expect([from, calls(from!).map(([to]) => to)]).toEqual([from, [`unresolved:${name}`]]);
    }
  });

  test("a bare name with exactly one candidate is kept at the name confidence", () => {
    expect(calls("py/svc/orm.py#one_candidate")).toEqual([["py/svc/orm.py#Audit.flush", "scope", NAME_CONFIDENCE]]);
  });

  test("effects follow the receiver's resolved type, not its variable name", () => {
    const fx = store.listEffects().map((e) => [e.symbolId, e.kind, e.operation, e.target, e.provenance.source]);
    // a field typed JdbcTemplate named "store"; a project method named update in the same file is not a sink
    expect(fx.filter(([id]) => String(id).startsWith(J))).toEqual([[`${J}Ledger.java#Ledger.record`, "db-write", "insert", "ledger", "scope"]]);
    // the SQLAlchemy rule wants a session-like receiver; a parameter "s: Session" qualifies through its type
    expect(fx.filter(([id]) => String(id).startsWith("py/"))).toEqual([["py/svc/orm.py#save", "db-write", "insert", "order", "scope"]]);
    expect(calls(`${J}Ledger.java#Ledger.record`)).toEqual([
      ["ext:org.springframework.jdbc.core#JdbcTemplate.update", "scope", TYPED_CONFIDENCE],
      [`${J}Ledger.java#Audit.update`, "scope", TYPED_CONFIDENCE],
    ]);
  });
});
