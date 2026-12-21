# Đánh Giá Toàn Bộ Hệ Thống `skim` Theo Nguyên Lý First Principles

- **Ngày đánh giá:** `2026-12-21`
- **Phạm vi:** `/Users/beowulf/Work/skim` tại `HEAD` `8de0fb9` + working tree chưa commit (`plan-mxswd3vm` A–M: 192 file sửa/xóa và 100+ file untracked)
- **Kết luận tổng thể (Verdict):** `STOP_AND_REDIRECT`

---

## Tuyên Ngôn & Kết Luận Tổng Thể: `STOP_AND_REDIRECT`

- **Loại sản phẩm (Product Category):** Công cụ code intelligence cục bộ (offline-first, single binary) phục vụ 2 nhóm consumer chính: (1) coding agents qua stdio MCP server (10 tools) trong lúc đang chỉnh sửa code, và (2) developer/CI gates qua CLI (`check`, `blast`, `review`, `ci`, điều hướng).
- **Biên giới đánh giá:** Toàn bộ workspace `/Users/beowulf/Work/skim` (~116.4k LOC Rust trên 3 crates + `bench/` + 14 specs `docs/specs/a..m`), tại trạng thái working tree hiện tại (`HEAD` `8de0fb9` + 192 file sửa/xóa và 100+ file untracked thuộc kế hoạch A–M trong [CAPABILITY-MAP.md](../CAPABILITY-MAP.md)).
- **Giả định cốt lõi:** Bản prototype TypeScript/Bun ("the reference") đã bị xóa vĩnh viễn ở commit `adf0117`; Rust là runtime sản xuất duy nhất. Repo thực tế cần chạy ổn định ở quy mô 3.000–20.000+ file với nhiều tiến trình CLI/MCP/watch truy cập đồng thời.
- **Lý do ra kết luận `STOP_AND_REDIRECT`:** Coverage gate (9/9 hạng mục) đã đạt; hệ thống tồn tại **5 `ARCHITECTURE_DEFECT` nghiêm trọng**, trong đó 4 lỗi đòi hỏi **di dời hoặc loại bỏ owner/state thẩm quyền cốt lõi** (cơ chế freshness + write-lock của `.skim/skim.db`, lớp mô phỏng JS/Bun/TS5 bao trùm 71% codebase, kiến trúc 8–10 engine parse AST tách rời gây phình RAM `1.33 GB`, và việc nhồi thêm test-runner sandbox macOS-only + 14 spec mới trong khi các SLO lõi `<100 ms` MCP, `<500 ms` warm check, đa tiến trình an toàn vẫn chưa đạt).
  - *Lưu ý:* `STOP_AND_REDIRECT` **không** có nghĩa là vứt bỏ `skim`. Phần lõi ý tưởng (evidence packet có kiểm chứng hash, Merkle + interface hash, differential property testing) rất sắc bén. Nó có nghĩa là **dừng ngay việc mở rộng bề mặt tính năng (36 lệnh CLI / 14 spec chưa commit) để tái cấu trúc lại 4 nền móng lõi trước**.

---

## 1. Bản Đồ Kỳ Vọng (First Principles) vs Thực Tế Quan Sát

| Trách nhiệm từ First Principles | Thiết kế chuẩn mực cần có | Thực tế trong `skim` hiện tại | Khoảng cách cấu trúc |
| --- | --- | --- | --- |
| **1. Freshness & Concurrency** | Kiểm tra freshness tốn $O(1)$–$O(\text{stat})$ ở read-path; không giữ SQLite write lock khi chạy compiler/IPC; luôn có `busy_timeout` cho đa tiến trình. | Mỗi lần đọc chạy lại 3 tiến trình `git`, 2 lần duyệt cây thư mục, hash mọi config, Tarjan SCC, 4× quét bảng `effects` trong `build_links`, và mở 1 SQLite in-memory scratch DB để kiểm tra schema; `write_plan` giữ `BEGIN IMMEDIATE` xuyên suốt TS compiler + LSP IPC (10s) + PageRank; **`skim.db` không set `busy_timeout`**. | **Gãy ở hot path:** Giải thích trực tiếp việc bản Rust **chậm hơn cả Bun** ở CLI/MCP query (`136–464 ms` vs mục tiêu `<100 ms`). |
| **2. Ngôn ngữ thực thi & Biểu diễn lõi** | Kiểu dữ liệu Rust tĩnh (`struct`/`enum`), regex tuyến tính UTF-8, parser native UTF-8, compiler cấu hình native. | **116/163 file production (71%)** vẫn chạy qua lớp giả lập JS/Bun (`js::Value`, `js::Object`, `regress` UTF-16, 4.6k LOC ép `tsrs` TS7 quay về TS5.9.3, `tree-sitter` UTF-16, SQL AST serialize qua JSON thành `js::Value`). `RulesConfig` parse ra struct typed rồi **vứt hết type** thành `js::Value`. | **Thuế di sản vĩnh viễn:** Mang ~8–10k LOC + 14 MB snapshot/tslibs chỉ để khớp 1 bản Bun đã bị xóa. |
| **3. Phân tích AST, IR & Taint đa ngôn ngữ** | 1 frontend/ngôn ngữ → 1 IR hàm dùng chung cho index, flow/slice, taint; giới hạn bộ nhớ compiler arena; phân tầng độ sâu theo ngôn ngữ có benchmark. | **8–10 AST walker độc lập** (~35k LOC): 4 walker `tsrs` + 5 walker `tree-sitter`; `taint_ts`/`taint_syntax` không chạy trên `stmt::Unit`; `.skim/skim.db` thiếu statement IR nên `context`/`slice`/`taint`/`pattern`/`radar` phải re-parse đĩa và nạp lại `tsrs::Project` (arena leak theo reload, nhân 3× trên 3 thread MCP = **1.33 GB RSS**). | **Nhân bản logic & bùng nổ RAM:** Tuyên bố 17 ngôn ngữ nhưng chỉ 4 ngôn ngữ có benchmark repo thật và 1 ngôn ngữ (Java OWASP) có ground truth. |
| **4. Blast Radius, CI Gate & Rule Check** | Diff theo commit dựa trên tái sử dụng index hiện tại; `ci` chỉ build base 1 lần; chỉ chạy phase rule được yêu cầu. | `blast/git.rs` checkout toàn bộ repo ra `/tmp` và index lại từ con số 0; **`skim ci` làm việc này 2 LẦN liên tiếp** (`blast` rồi `check --new-since`); `triage`/`audit`/`reproduce`/`prune` đều chạy toàn bộ 9 phase `run_checks`. | **Khuếch đại chi phí tuyến tính ×2 theo toàn repo** cho mọi PR nhỏ. |
| **5. Biên giới sản phẩm & Tính năng phụ trợ** | Tập trung sắc vào đọc/hiểu code & CI tĩnh; tính năng thử nghiệm/phá hủy tách rời khỏi binary chính. | 36 lệnh CLI, `ops.rs` phình lên **4.210 LOC**, ôm luôn: macOS-only `sandbox-exec` test runner copy cả `node_modules` ×64 (`prune`), client API giả định `gpt-6-luna`/`jev` chưa từng chạy live (`decide/`), brute-force RAM vector scan (`embed/`), heuristic regex chưa đo trên repo thật (`radar`/`change_radar`). | **Lệch Product Archetype:** 12 công cụ nhét vào 1 binary trước khi công cụ cốt lõi đạt SLO. |
| **6. Epistemic Trust & Verification** | Mọi trích dẫn khớp hash, tách biệt bằng chứng tĩnh với phỏng đoán, test chứng minh tính chất thực tế. | **Điểm sáng mạnh:** `cite.rs`, `claims.rs`, `merkle.rs`, property testing `a-testing`. **Nhưng** có drift nghiêm trọng ở `git.rs` (comment sai về optional locks), `skim_check` (`readOnlyHint: true` giả), `scan/osv.rs` thiếu guard URL, và `docs/benchmark.md` cũ/non-blind. | **Nền epistemic tốt bị kéo tụt bởi drift ở I/O & proof cũ.** |

---

## 2. Coverage Ledger (9/9 Hạng Mục — Đạt Cổng Kiểm Tra Step 6)

| Hạng mục | ID | Mục quan sát trong hệ thống | Vị trí đại diện | Audit Slice |
| --- | --- | --- | --- | --- |
| **1. Entry points** | `L1.1` | CLI 36 lệnh (`usage.rs` parse chuỗi help lấy tên lệnh; `with_session` luôn `refresh()`) | [cli.rs](../crates/skim/src/cli.rs#L342-L355), [usage.rs](../crates/skim/src/usage.rs#L225-L240) | S1, S4, S5 |
| | `L1.2` | Stdio MCP server 10 tools (`rmcp` + Tokio 2 threads + Pool 1 writer / 2 readers + Zod emulation) | [mcp/mod.rs](../crates/skim/src/mcp/mod.rs#L270-L315), [tools.json](../crates/skim/src/mcp/tools.json) | S1, S6 |
| | `L1.3` | Watch daemon (`notify::RecommendedWatcher` + debounce + interval reconcile) | [watch.rs](../crates/skim/src/watch.rs#L1-L150) | S1 |
| **2. Authoritative state** | `L2.1` | `.skim/skim.db` (18 bảng, FTS5 trigram+porter, WAL, **không `busy_timeout`**, scratch-DB schema check) | [store/mod.rs](../crates/skim/src/store/mod.rs#L357-L385), [schema.sql](../crates/skim/src/store/schema.sql) | S1 |
| | `L2.2` | Lớp mô phỏng JS/Bun (`js::Value`, `jsre`, `yaml`, `RulesConfig.document`, `FindingFact.evidence`) | [js.rs](../crates/skim-core/src/js.rs#L11-L36), [config/mod.rs](../crates/skim/src/config/mod.rs#L742-L770) | S2 |
| | `L2.3` | Cache revision DB `.skim/{base,head}-*.db` (LRU 24 file / 512 MiB) | [blast/git.rs](../crates/skim/src/blast/git.rs#L655-L828) | S4 |
| | `L2.4` | State phụ trợ: `lsp-cache.json`, `osv/`, `owners/`, `.skim-triage.yaml`, `vectors.db`, `telemetry.db`, `findings/`, `prune/` | [lsp/mod.rs](../crates/skim/src/lsp/mod.rs#L279-L297), [embed/mod.rs](../crates/skim/src/embed/mod.rs#L384-L540), [telemetry.rs](../crates/skim/src/telemetry.rs#L178-L226) | S5, S6 |
| | `L2.5` | In-memory worker state: 3× `Compiler` (tối đa 8 `Project` + 4096 `Unit`/thread), `Store.shared`, `SentSections` (512) | [slice/source.rs](../crates/skim/src/slice/source.rs#L39-L79), [mcp/mod.rs](../crates/skim/src/mcp/mod.rs#L42-L135) | S1, S3 |
| **3. Durable effects** | `L3.1` | Ghi index/findings/check_cache/verdicts vào `.skim/skim.db` | [index/mod.rs](../crates/skim/src/index/mod.rs#L883-L990), [rules/check.rs](../crates/skim/src/rules/check.rs#L59-L68) | S1, S4 |
| | `L3.2` | Di chuyển/khôi phục file nguồn repo (`prune apply`/`undo` qua `renameatx_np` macOS-only) | [prune.rs](../crates/skim/src/rules/prune.rs#L888-L1155), [prune_fs.rs](../crates/skim/src/rules/prune_fs.rs#L178-L203) | S5 |
| | `L3.3` | Chỉnh sửa file config 7 coding agents + `AGENTS.md`/`CLAUDE.md` + `.skim-bak` (non-atomic) | [install/mod.rs](../crates/skim/src/install/mod.rs#L335-L351) | S6 |
| | `L3.4` | Xuất file: `report.html`, `index.scip`, SARIF, `$GITHUB_STEP_SUMMARY`, artifacts/caches | [ci.rs](../crates/skim/src/review/ci.rs#L55-L78), [artifact.rs](../crates/skim/src/artifact.rs) | S4, S5, S6 |
| **4. Expensive ops** | `L4.1` | Freshness plan mỗi lần đọc (3× git, 2× walk, `Project::load`, `global_salt`, SCC, 4× `list_effects` `build_links`) | [index/mod.rs](../crates/skim/src/index/mod.rs#L333-L485), [link/mod.rs](../crates/skim/src/link/mod.rs#L156-L598) | S1 |
| | `L4.2` | Cold `tsrs` `new_program` cho 1-file edit + bump arena `Project.region` leak qua `release_program` + on-demand `SourceView::loaded` | [program.rs](../crates/skim/src/extract/program.rs#L354-L550) | S2, S3 |
| | `L4.3` | 8–10 AST walker song song (~35k LOC), `jsre` UTF-16 + $O(M\cdot N)$ clone, `lang/tree` UTF-16, `lang/sql` JSON AST | [taint_syntax.rs](../crates/skim/src/slice/taint_syntax.rs), [stmt_syntax.rs](../crates/skim/src/slice/stmt_syntax.rs), [jsre.rs](../crates/skim-core/src/jsre.rs#L103-L137) | S2, S3 |
| | `L4.4` | Materialize toàn repo ra `/tmp` + index cold (`blast/git.rs`); **`ci` chạy 2 lần liên tiếp** | [ci.rs](../crates/skim/src/review/ci.rs#L31-L37), [blast/git.rs](../crates/skim/src/blast/git.rs#L737-L828) | S4 |
| | `L4.5` | `rank_symbols` + `replace_links` trong write-lock; `discover --embed` load toàn bảng vector; `prune --check` copy cả `node_modules` ×64; `packet::envelope` deep-clone bisection; `rank_documents` 69 FTS5 query/lần | [embed/mod.rs](../crates/skim/src/embed/mod.rs#L515-L538), [prune.rs](../crates/skim/src/rules/prune.rs#L542-L776), [search.rs](../crates/skim/src/store/search.rs#L289-L370) | S1, S4, S5, S6 |
| **5. Queues** | `L5.1` | MCP `Lane` (`sync_channel(4)` + `Semaphore(4)`), reader stale fallback → writer | [mcp/mod.rs](../crates/skim/src/mcp/mod.rs#L146-L217) | S1 |
| | `L5.2` | `watch` `sync_channel(1)`; `par::map` (8 scoped threads); LSP pipeline `concurrency=4` (buffer stdout vô hạn). *Derived absence:* không có persistent job queue. | [par.rs](../crates/skim/src/par.rs), [lsp/client.rs](../crates/skim/src/lsp/client.rs#L106-L127) | S1, S6 |
| **6. Schedulers** | `L6.1` | `watch::Due` (`QUIET=200ms`, `MAX_DELAY=2s`, `RETRY=1s`, `interval=10s`) | [watch.rs](../crates/skim/src/watch.rs#L96-L145) | S1 |
| | `L6.2` | MCP worker `IDLE = 30s` memory release timer. *Derived absence:* không có GC/TTL sweeper cho `verdicts`, `lsp-cache.json`, `owners/`, `osv/`. | [mcp/mod.rs](../crates/skim/src/mcp/mod.rs#L223-L260) | S1, S6 |
| **7. External outputs** | `L7.1` | CLI stdout (`Packet` text/JSON/MD/SARIF/dot/mermaid), stderr, exit code 0/1/2/3 | [cli.rs](../crates/skim/src/cli.rs#L276-L300), [packet.rs](../crates/skim-core/src/output/packet.rs) | S2, S4, S6 |
| | `L7.2` | MCP stdio JSON-RPC (`text` + `structuredContent`, cả 2 cùng bị budget-compact) | [mcp/mod.rs](../crates/skim/src/mcp/mod.rs#L497-L508) | S1, S6 |
| | `L7.3` | Outbound HTTP (`http.rs` tạo `ureq::Agent` mới mỗi request): OSV (thiếu `server_root` check), System-1 (`jev`/`subq`/`openai` `gpt-6-luna`), Embeddings (`ollama`/`openai`) | [http.rs](../crates/skim/src/http.rs#L16-L37), [osv.rs](../crates/skim/src/scan/osv.rs#L156-L190), [provider.rs](../crates/skim/src/decide/provider.rs#L4-L97) | S5, S6 |
| | `L7.4` | Subprocess IPC: `git` (2× spawn/call; thiếu `GIT_OPTIONAL_LOCKS=0`), LSP stdio, macOS `sandbox-exec` | [git.rs](../crates/skim/src/git.rs#L81-L96), [prune_sandbox.rs](../crates/skim/src/rules/prune_sandbox.rs) | S1, S4, S5, S6 |
| | `L7.5` | Xuất file tĩnh: HTML report (nhúng JS transpile từ Bun), SCIP proto3, SARIF | [layout_js.rs](../crates/skim/src/report/layout_js.rs), [scip.rs](../crates/skim/src/export/scip.rs) | S2, S5, S6 |
| **8. Deployment boundaries** | `L8.1` | 1 binary, 3 crates (`skim`, `skim-core`, `skim-grammars`), nhúng 15 grammar + 3.3 MB TS 5.9.3 libs | [Cargo.toml](../Cargo.toml), [j-modularity.md](specs/j-modularity.md) | S2, S6 |
| | `L8.2` | Khóa cứng Unix/POSIX (`libc`, `ino`, `O_NOFOLLOW`, `npath`) + khóa cứng macOS cho `prune` | [fsx.rs](../crates/skim/src/fsx.rs#L9-L95), [prune_fs.rs](../crates/skim/src/rules/prune_fs.rs#L178-L203) | S5, S6 |
| | `L8.3` | Offline-by-default & repo không thể bật System-1/embed/telemetry; MCP chặn model/prune (nhưng `skim_check` khai sai `readOnlyHint: true`) | [tools.json](../crates/skim/src/mcp/tools.json#L415) | S5, S6 |
| **9. Cited proof** | `L9.1` | 517 tests: 26 parity tests (10.7 MB snapshot Bun cũ, 3 test cần `node_modules`) + 204 behavioral/property/adversarial tests | [index/frontend.rs](../crates/skim/src/index/frontend.rs#L310-L873), [a-testing.md](specs/a-testing.md) | S2, S3, S6 |
| | `L9.2` | `docs/benchmark.md` (đóng băng 16/12, máy tải nặng load 8–26, đối thủ đo trên Bun 11/12, OWASP non-blind, chưa đo A–M) | [benchmark.md](benchmark.md#L586-L680) | S1, S3, S4, S5, S6 |
| | `L9.3` | Scripted agent bench (108 task / 5 repo nhỏ, không LLM thật) + 14 specs A–M. *Derived absence:* 0 live provider test, 0 scale/contention CI gate, 0 Linux test. | [g-agent-bench.md](specs/g-agent-bench.md) | S5, S6 |

*Exclusions:* Không có dòng nào bị loại trừ; toàn bộ 28 dòng ledger trên đủ 9 hạng mục đều đã đi qua đối chiếu Slice 1–6.

---

## 3. Các Phát Hiện Xếp Hạng Theo Chi Phí Khi Giữ Nguyên (Ranked Findings)

### Hạng 1 — `F1` [`ARCHITECTURE_DEFECT`]: Hot-Path Freshness Quá Tốn Kém + Giữ SQLite Write-Lock Xuyên Compiler/LSP/PageRank + Thiếu `busy_timeout`

- **Bằng chứng production:**
  1. **Mọi lần đọc** ([cli.rs:with_session](../crates/skim/src/cli.rs#L342-L355), [mcp/mod.rs:read](../crates/skim/src/mcp/mod.rs#L744-L756) → [ops.rs:read_current](../crates/skim/src/ops.rs#L110-L126) → [index/mod.rs:plan_changes](../crates/skim/src/index/mod.rs#L807-L837)) đều thực hiện trọn gói: reload YAML → `git_files` (spawn **3 tiến trình `git`** + `symlink_metadata` từng file, [workspace.rs:235-272](../crates/skim/src/workspace.rs#L235-L272)) → `Project::load` (parse mọi `tsconfig.json` + **duyệt thư mục đĩa lần thứ 2** trong `filematch::match_files`, [program.rs:354-463](../crates/skim/src/extract/program.rs#L354-L463)) → `global_salt` (đọc & sha256 mọi `package.json`, lockfile, `go.mod`, `Cargo.toml`, `compile_commands.json`) → `stat` lại toàn bộ file → chạy Tarjan SCC `merkle_hashes` → chạy toàn bộ `build_links` (đọc lại OpenAPI/Backstage YAML + **4 lần quét toàn bảng `store.list_effects()`**, [link/mod.rs:156,254,342,576](../crates/skim/src/link/mod.rs#L156)).
  2. Mỗi lần mở `.skim/skim.db` (mọi lệnh CLI và mỗi reader MCP), [store/mod.rs:init_schema](../crates/skim/src/store/mod.rs#L1595-L1653) tạo 1 **SQLite in-memory database mới**, chạy toàn bộ DDL gồm 2 bảng FTS5 và chạy 36 lệnh `PRAGMA table_info` để so schema!
  3. Khi 1 file vừa sửa trên MCP: reader chạy hết quy trình (1) rồi trả `Stale`, đẩy sang writer — writer gọi `session.refresh()` chạy lại quy trình (1) **lần thứ 2**.
  4. Trong [index/mod.rs:write_plan](../crates/skim/src/index/mod.rs#L883-L990), `store.write_transaction` (`BEGIN IMMEDIATE`) giữ khóa ghi SQLite xuyên suốt: `tsrs` compilation, **`with_lsp` gọi IPC ra language server với timeout 10 giây**, `replace_links` toàn workspace, và `store.rank_symbols()` (50 vòng PageRank toàn đồ thị).
  5. Trớ trêu là [telemetry.rs:191](../crates/skim/src/telemetry.rs#L191) và [embed/mod.rs:446](../crates/skim/src/embed/mod.rs#L446) đều set `busy_timeout`, nhưng **database chính `.skim/skim.db` ([store/mod.rs:357-385](../crates/skim/src/store/mod.rs#L357-L385)) hoàn toàn KHÔNG set `PRAGMA busy_timeout`** (mặc định = `0 ms`)!
- **Giả định ẩn (Hidden premise):** "Mọi câu truy vấn phải tự chứng minh lại từ con số 0 rằng toàn bộ đồ thị file/tsconfig/link khớp đĩa, và mọi bước từ biên dịch đến LSP đến ghi DB phải nằm trong một transaction `BEGIN IMMEDIATE` duy nhất."
- **Thuế & tuyến khuếch đại (Tax & Amplification):**
  - Chi phí đọc tăng theo $O(F + E_{\text{effects}})$ dù câu hỏi chỉ đọc 1 symbol. Đây là nguyên nhân trực tiếp khiến Rust **thua chính Bun** và thua `srcwalk`/`codegraph` 3–6× trên CLI query (`269 ms` vs `86 ms` trên `ts-outline`, `105 ms` vs `16 ms` trên `java-petclinic`) và trượt mục tiêu MCP `<100 ms` (`136–464 ms` trên `ts-outline`, [benchmark.md:476,637](benchmark.md#L637)).
  - Trong môi trường có 2 tiến trình ghi song song (`skim watch` + CLI, 2 agent song song, hoặc `skim mcp` + `skim check`), tiến trình thứ hai gặp ngay `SQLITE_BUSY` ("database is locked") trong suốt cửa sổ giữ lock kéo dài hàng giây (hoặc 10 giây nếu bật LSP).

---

### Hạng 2 — `F2` [`ARCHITECTURE_DEFECT`]: Lớp Giả Lập Runtime JS/Bun/TS5 "Thây Ma" Chi Phối 71% Codebase Rust

- **Bằng chứng production:**
  1. [config/mod.rs:742-770](../crates/skim/src/config/mod.rs#L742-L770) parse `.skim-rules.yaml` vào struct Rust có kiểu đầy đủ (`Rules`, `Forbidden`, `Pattern`, `Taint`, `Lsp`...), rồi **lập tức xóa sạch kiểu** qua `serde_json::to_value(data).into()` vào `RulesConfig.document: js::Value`. Hậu quả: **116/163 file non-test (71%)** chứa **1.226 điểm truy cập `js::Value`** (chưa kể `FindingFact.evidence: js::Value`, `Packet.data: js::Value`, `from_js` / `to_js` ở [model.rs:212-496](../crates/skim-core/src/model.rs#L212-L496)).
  2. [js.rs](../crates/skim-core/src/js.rs#L11-L36) + [jsre.rs](../crates/skim-core/src/jsre.rs#L65-L140): tái hiện `js::Object` tách key mảng số nguyên, `Date`/`Set`/`Map`/`Symbol`/`Bytes`, gọi `unsafe { libc::localtime_r }` kéo `libc` vào crate "thuần tính toán" `skim-core`, format số bằng `format!("{:.1100}")` (`to_fixed` cấp phát 1.1 KB/float), và ép mọi regex chạy qua `regress` UTF-16 — cấp phát `Vec<u16>` ở mỗi lệnh gọi, **`units.clone()` trong vòng lặp mỗi match ($O(\text{matches} \times N)$)** ở `replace_with` ([jsre.rs:103-114](../crates/skim-core/src/jsre.rs#L103-L114)), và hở **backtracking ReDoS** với regex từ `.skim-rules.yaml` / `discover --regex`.
  3. **~4.600 LOC + 3.3 MB `tslibs`** ([extract/options.rs](../crates/skim/src/extract/options.rs) 1.986L, [resolver.rs](../crates/skim/src/extract/resolver.rs) 1.881L, [filematch.rs](../crates/skim/src/extract/filematch.rs) 523L, [ts5opts.rs](../crates/skim/src/extract/ts5opts.rs) 199L, [tslibs.rs](../crates/skim/src/extract/tslibs.rs)) tồn tại chỉ để **chống lại `tsrs` (TypeScript 7)** nhằm bắt nó cư xử giống TypeScript 5.9.3 — nhưng vẫn còn 62 delta TS7 không thể vá ([index/frontend.rs:820-873](../crates/skim/src/index/frontend.rs#L820-L873)).
  4. [lang/tree.rs:157-170](../crates/skim/src/lang/tree.rs#L157-L170) mã hóa toàn bộ source sang UTF-16 (`parse_utf16_le`) để giả lập `web-tree-sitter`; [lang/sql.rs:88-115](../crates/skim/src/lang/sql.rs#L88-L115) serialize AST Rust native của `sqlparser` sang `serde_json` → `js::Value` rồi đi bộ bằng string key; [mcp/mod.rs:403-485](../crates/skim/src/mcp/mod.rs#L403-L485) tự code lại chuỗi lỗi của Zod; [report/layout_js.rs](../crates/skim/src/report/layout_js.rs) nhúng bản JS transpile từ Bun trùng lặp `layout.rs`; 26 test + **10.7 MB snapshot JSON** khóa chặt mọi hành vi kỳ dị của bản Bun đã xóa.
- **Giả định ẩn:** "Parity từng byte với bản TypeScript/Bun cũ là bất biến vĩnh viễn ngay cả sau khi bản Bun đã bị xóa."
- **Thuế & tuyến khuếch đại:** Đóng thuế kép về CPU/RAM (UTF-16 copy, JSON round-trip, $O(M\cdot N)$ regex), làm mất an toàn kiểu tĩnh của Rust ở 71% codebase (lỗi chính tả key gây panic hoặc silent default), và khóa chết khả năng nâng cấp `tsrs` hay tái cấu trúc schema.

---

### Hạng 3 — `F3` [`ARCHITECTURE_DEFECT`]: 8–10 Engine Duyệt AST Tách Rời + Index Không Đủ Dữ Liệu Buộc Nạp Lại Compiler Gây Phình RAM `1.33 GB`

- **Bằng chứng production:**
  1. Codebase duy trì **4 `tsrs` AST walker và 5 `tree-sitter` walker độc lập** (~35.000 LOC chia nhánh thủ công theo từng ngôn ngữ): `extract/` (9.7kL), `lang/` (11.8kL; `syntax.rs` 5.458L), `slice/stmt_ts.rs` (1.048L), `slice/stmt_syntax.rs` + `syntax_lang.rs` (5.871L), `slice/taint_ts.rs` (1.565L), `slice/taint_syntax.rs` + `taint_catalog.rs` (8.358L), `rules/pattern.rs` + `pattern_ts.rs` (2.255L), `rules/config_ast.rs` (911L), `nav/regions.rs` (244L). **Cả hai bộ taint (`taint_ts` và `taint_syntax`) đều KHÔNG chạy trên `stmt::Unit`/`flow::Cfg`** mà đi duyệt raw AST từ đầu!
  2. `.skim/skim.db` không lưu statement/guard/CFG hay taint summary, nên `context`, `explore`, `slice`, `idempotency`, `radar`, `taint`, `pattern` buộc phải **vòng qua index**, đọc lại file đĩa, parse lại `tree-sitter` theo từng symbol (không có tree cache cấp file trong [slice/source.rs:222-227](../crates/skim/src/slice/source.rs#L222-L227)), hoặc dựng mới **toàn bộ `tsrs` `Program` + `Checker`** ([slice/source.rs:167-182](../crates/skim/src/slice/source.rs#L167-L182)). Thậm chí [rules/pattern.rs:1267-1284](../crates/skim/src/rules/pattern.rs#L1267-L1284) tự dựng 1 `SyntaxProject::new` mới tinh (lại **quên** `.with_compile_db`)!
  3. **Bùng nổ bộ nhớ:** [extract/program.rs:348,536-550](../crates/skim/src/extract/program.rs#L536-L550) dùng bump arena `Project.region` chỉ giải phóng khi `Project` drop; `release_program` gọi `unsafe { free_unshared_program }` để lại toàn bộ `SourceFile` và dữ liệu binder/checker dính trong arena, rò rỉ tăng dần qua từng vòng extract. Trong [mcp/mod.rs:270-315](../crates/skim/src/mcp/mod.rs#L270-L315), **3 thread (1 writer + 2 readers) mỗi thread ôm 1 `Compiler` riêng giữ tối đa 8 `Project` + 4.096 `Unit`** ([slice/source.rs:39-40](../crates/skim/src/slice/source.rs#L39-L40)) → giải thích trực tiếp con số **`1.33 GB` RSS** chưa được điều tra của MCP trên `ts-outline` ([benchmark.md:663](benchmark.md#L663)).
  4. **Bẫy "Imported completeness" (17 ngôn ngữ):** Chỉ 4 ngôn ngữ (TS, Python, Go, Java) được benchmark trên repo thật; chỉ Java có ground truth độc lập (OWASP: điểm blind ban đầu là **0.031 / 0.040 / 0 / 0** trước khi tune không-blind lên 1.000). 13 ngôn ngữ còn lại gánh hàng chục nghìn dòng phân nhánh thủ công chưa kiểm chứng thực chiến (thêm bất đối xứng lỗi: `SyntaxProject::read`/`tree::parse` **panic** ở [lang/syntax.rs:661-677](../crates/skim/src/lang/syntax.rs#L661-L677) trong khi `extract/` trả `Result`).
- **Giả định ẩn:** "Mỗi loại phân tích cần 1 AST walker riêng cho tất cả 17 ngôn ngữ, và bộ nhớ compiler có thể giữ riêng ở từng worker thread."
- **Thuế & tuyến khuếch đại:** Mỗi lần thêm/sửa ngữ nghĩa 1 ngôn ngữ phải sửa 3–5 nơi (kèm 3–4 catalog tách biệt: `extract/catalog`, `lang/catalog`, `taint_catalog`, `pattern_pack`); RAM tăng theo $\text{Workers} \times \text{TSConfig\_Closure}$; tốc độ sửa 1 file TS phải parse+bind lại toàn bộ tsconfig program ở chế độ `single_threaded = True`.

---

### Hạng 4 — `F4` [`ARCHITECTURE_DEFECT`]: Materialize Toàn Repo Cho Base Revision & `run_checks` Nguyên Khối (Gây Build Đúp Trong `skim ci`)

- **Bằng chứng production:**
  1. [review/ci.rs:31-37](../crates/skim/src/review/ci.rs#L31-L37): `skim ci` gọi `ops::blast` (build `base-<sha>.db` với `with_findings = false` → `meta.findings = "none"`), ngay dòng sau gọi `ops::check --new-since base` (`with_findings = true`), hàm [blast/git.rs:valid_cache](../crates/skim/src/blast/git.rs#L655-L666) từ chối cache vì `findings != "complete"` và **checkout lại toàn bộ repo ra `/tmp` + index lại từ đầu lần thứ 2**!
  2. [blast/git.rs:737-828](../crates/skim/src/blast/git.rs#L737-L828) luôn index cold toàn bộ commit base (không copy/seed từ `.skim/skim.db` để chỉ re-extract phần file diff), symlink `node_modules` của HEAD vào commit cũ (sai lệch ngữ nghĩa khi dep thay đổi), và hash mtime của `node_modules` + binary vào `inputs_key` khiến cache dễ bị vô hiệu hóa hàng loạt.
  3. [rules/check.rs:run_checks](../crates/skim/src/rules/check.rs#L22-L75) chạy tất cả 9 phase và ghi đè bảng `findings` mỗi lần gọi; `ops::triage` ([ops.rs:3142](../crates/skim/src/ops.rs#L3142)), `ops::audit` ([ops.rs:3240](../crates/skim/src/ops.rs#L3240)), `rules/reproduce.rs:116`, `rules/prune.rs:113` đều chạy full `run_checks` dù chỉ cần 1 ID/1 phase! Ngoài ra, `unused`, `packages`, `idempotency`, `arch` hoàn toàn không có trong `check_cache` (khiến warm `check` mất `490–1045 ms` trên `ts-outline` và `534–1707 ms` trên OWASP — trượt mục tiêu `<500 ms`).
  4. [blast/blast.rs:342-354,623-650](../crates/skim/src/blast/blast.rs#L623-L650) nạp toàn bộ symbols cả repo vào RAM cho cả base và head, và duyệt từng dòng thay đổi × mọi symbol trong file ($O(\text{lines} \times \text{symbols})$).
- **Giả định ẩn:** "So sánh với commit base chỉ có thể làm bằng cách dựng 1 bản checkout đầy đủ và index cold toàn bộ; mọi consumer của finding đều có thể trả giá chạy full `run_checks`."
- **Thuế & tuyến khuếch đại:** Chi phí `skim ci` = **2× cold index toàn repo + 2× cold check toàn repo** trên mỗi PR commit base mới; mọi `triage`/`audit`/`reproduce` trên repo lớn phải chờ toàn bộ bộ rule chạy lại.

---

### Hạng 5 — `F5` [`ARCHITECTURE_DEFECT`]: Phình Phạm Vi & Lệch Archetype (`prune --check` Là Test-Runner Sandbox macOS-Only Copy `node_modules` ×64 Trong Công Cụ Phân Tích Tĩnh)

- **Bằng chứng production:**
  1. [rules/prune.rs:483-511,542-776](../crates/skim/src/rules/prune.rs#L542-L776), [prune_sandbox.rs](../crates/skim/src/rules/prune_sandbox.rs), [prune_fs.rs:178-203](../crates/skim/src/rules/prune_fs.rs#L178-L203) (~1.974 LOC):
     - Thực hiện một loại sản phẩm hoàn toàn khác (orchestrator chạy build/test phá hủy trong OS sandbox + di chuyển mã nguồn kèm undo journal).
     - Khóa cứng **macOS-only** dựa trên `/usr/bin/sandbox-exec` (Apple đã deprecate), private API `sandbox_check` + `proc_listallpids`, và `renameatx_np(..., RENAME_EXCL)` — **từ chối chạy hoàn toàn trên Linux CI và Windows**.
     - `copy_tree` sao chép **toàn bộ thư mục dự án BAO GỒM `node_modules`** vào snapshot và **tạo bản copy mới cho mỗi vòng bisect (tối đa 64 lần)**! Trên một monorepo JS thực tế (`node_modules` 500 MB–2 GB), chạy `prune --check` ghi 32–128 GB lên `/tmp`!
  2. Bức tranh rộng hơn: `skim` hiện ôm **36 lệnh CLI** và 14 specs A–M chưa commit, với 12 vai trò sản phẩm chồng chéo, trong khi các mục tiêu lõi (`<100 ms` MCP, `<500 ms` warm check, `<300 MB` RAM, multi-process lock safety, self-check `skim check --root .` sạch lỗi) vẫn đang lỗi hoặc chưa đạt.
- **Giả định ẩn:** "Mọi bước từ phát hiện dead-code đến chạy sandbox test & xóa file đều nên sống bên trong cùng 1 binary phân tích tĩnh."
- **Thuế & tuyến khuếch đại:** Gánh 2.000 LOC FFI hệ điều hành dễ vỡ theo bản cập nhật macOS, làm lệch cam kết đa nền tảng & read-only của `skim`, và đốt dung lượng/I/O đĩa theo $O(\text{runs} \times (\text{repo} + \text{node\_modules}))$.

---

### Hạng 6 — `F6` [`OWNER_DEFECT`]: Vòng Đời Tiến Trình LSP, Nguy Cơ Deadlock Pipe & Cross-Language Salt Coupling

- **Bằng chứng production:**
  - [lsp/mod.rs:475-491,640-715](../crates/skim/src/lsp/mod.rs#L475-L491): Khởi chạy mới 1 language server cho mỗi `(project, round, language)` khi index và cho **mỗi câu lệnh `refs`** — với `rust-analyzer`/`jdtls`, cold start tốn 10–30 giây/lần.
  - [lsp/client.rs:58-68,106-127,137](../crates/skim/src/lsp/client.rs#L58-L68): `Writer::send` nuốt hết lỗi I/O (`let _ =`) và không có write timeout; khi stdin pipe đầy vì server treo, cả main thread lẫn reader thread (vốn gọi `writer.send` để trả lời server request) đều deadlock. Buffer đọc stdout trong `drain()` không có giới hạn kích thước.
  - [lsp/mod.rs:279-297](../crates/skim/src/lsp/mod.rs#L279-L297): Ghi đè `.skim/lsp-cache.json` **non-atomic** (`std::fs::write`, không lock) ngay cả khi 100% cache hit hoặc transaction SQLite sau đó rollback, và không bao giờ dọn file đã xóa.
  - [lsp/mod.rs:124-156](../crates/skim/src/lsp/mod.rs#L124-L156): `lsp_salt` gộp stat của cả 5 binary LSP vào `global_salt` — cập nhật `rust-analyzer` vô hiệu hóa toàn bộ index Python và TypeScript!
- **Tuyến khuếch đại:** Kết hợp với `F1` (chạy bên trong `BEGIN IMMEDIATE`), 1 LSP treo chặn toàn bộ các tiến trình khác đọc/ghi trong suốt `timeoutMs` rồi hủy bỏ toàn bộ phần file còn lại của ngôn ngữ đó.

---

### Hạng 7 — `F7` [`OWNER_DEFECT`]: God-Module `ops.rs` (4.210 LOC) & Ghép Chặt `packet.rs` Qua Stringly-Typed JSON Pointer

- **Bằng chứng production:**
  - [ops.rs](../crates/skim/src/ops.rs) (4.210 LOC) trộn lẫn: quản lý `Session` & git diff cache, nghiệp vụ 17 lệnh, dựng tay `js::Value` JSON, chọn citation/section, và điều phối System-1.
  - [packet.rs:995-1015,1134-1267](../crates/skim-core/src/output/packet.rs#L995-L1015): `Section.items` ràng buộc dòng văn bản với phần tử trong `Packet.data: js::Value` bằng chuỗi JSON Pointer (nếu producer đổi tên field sẽ **panic lúc runtime** trong `remove()`), đồng thời `envelope()` deep-clone `Packet.data` và serialize toàn bộ JSON lặp đi lặp lại trong vòng lặp nhị phân đo budget.

---

### Hạng 8 — `F8` [`OWNER_DEFECT`]: Ranh Giới I/O, Mạng & Tính Nguyên Tử Không Đồng Nhất

- **Bằng chứng production:**
  - [scan/osv.rs:156,178-190](../crates/skim/src/scan/osv.rs#L156-L190): `SKIM_OSV_URL` **không đi qua `url::server_root`** (cho phép HTTP không phải loopback, trái ngược chính sách của System-1 và embed) và in lại tối đa 300 byte body lỗi từ server không tin cậy.
  - [http.rs:16-37](../crates/skim/src/http.rs#L16-L37): Tạo mới `ureq::Agent` + `TlsConfig` trên **mỗi request**, mất hoàn toàn TCP/TLS keep-alive khi batch OSV/System-1/embed.
  - Ghi file không nguyên tử / thiếu `O_NOFOLLOW`: [install/mod.rs:335-351](../crates/skim/src/install/mod.rs#L335-L351) (`std::fs::copy`/`write` theo symlink thay vì `fsx::write_atomic`), [rules/triage.rs:86-90](../crates/skim/src/rules/triage.rs#L86-L90) (`std::fs::write`), [store/mod.rs:1656](../crates/skim/src/store/mod.rs#L1656) mở `skim.db` không có `SQLITE_OPEN_NOFOLLOW` (trong khi `vectors.db` có), `owners.rs` và `osv.rs` dùng temp chỉ theo PID không `fsync`.
  - [install/toml.rs:64-74](../crates/skim/src/install/toml.rs#L64-L74): Scanner TOML đếm chẵn/lẻ `"""`/`'''` theo dòng mà không bỏ qua comment `#` hay chuỗi trích dẫn đơn → dễ lệch trạng thái khi gặp `# """`.

---

### Hạng 9 — `F9` [`IMPLEMENTATION_DRIFT`]: Tuyên Bố Thiếu Cơ Chế (Mechanism-Free Claims) & Lệch Tài Liệu/Metadata/Benchmark

- **Bằng chứng production:**
  1. [git.rs:81-96](../crates/skim/src/git.rs#L81-L96): Doc comment khẳng định `"takes no optional lock, so git neither runs the repository's programs nor refreshes its index"`, **nhưng toàn bộ crate không hề truyền `GIT_OPTIONAL_LOCKS=0` hay `--no-optional-locks`**! Ngoài ra, mọi `git()`/`try_git()` (trừ `workspace.rs`) spawn **2 tiến trình `git`** (`git config` + lệnh chính) và spawn thêm 1 thread đẩy stdin ngay cả khi `stdin` rỗng.
  2. [mcp/tools.json:415](../crates/skim/src/mcp/tools.json#L415): `skim_check` khai báo `"readOnlyHint": true` trong khi thực tế ghi bảng `findings` và `check_cache` vào `.skim/skim.db` (và [mcp/mod.rs:514](../crates/skim/src/mcp/mod.rs#L514) bắt buộc đưa vào writer lane!).
  3. [README.md](../README.md):
     - Dòng 562 ([README.md:562](../README.md#L562)) ghi `skim watch` chỉ poll ("no file-system events") — sai sự thật vì [watch.rs](../crates/skim/src/watch.rs#L1-L14) dùng FSEvents/inotify qua `notify`.
     - Dòng 150–151 quảng bá `prune --check` không ghi ràng buộc macOS-only.
     - Dòng 59 nói `bench/` không cần cho `cargo test --locked`, nhưng [benchmark.md:679-680](benchmark.md#L679-L680) thừa nhận 3 parity test cần `node_modules` (symlink tới `bench/node_modules`).
     - Thiếu lệnh `skim terms` (36 lệnh thực tế) và ghi số RAM Bun cũ (`>2 GB`).
  4. [benchmark.md:606](benchmark.md#L606) tuyên bố `skim check --root .` exit 0 không có finding, nhưng binary hiện tại tự kiểm tra chính repo của mình **exit 1 với 15 findings** (bao gồm false positive trên `@types/node`); bản Rust bị tụt tốc độ ở CLI/MCP queries nhưng bị bỏ qua trong phần tổng kết văn xuôi; và toàn bộ 14 spec A–M chưa có bất kỳ đo đạc thực địa nào trên 6 repo chuẩn.

---

### Hạng 10 — `F10` [`INSUFFICIENT_EVIDENCE`]: Giá Trị Thực Địa Chưa Được Chứng Minh Của `radar` / `radar --goal` / `radar change` (~2.367 LOC)

- **Bằng chứng & ẩn số quyết định:**
  - [rules/radar.rs](../crates/skim/src/rules/radar.rs#L265-L314) tự tách tham số bằng cắt chuỗi thủ công thay vì dùng AST; [rules/goal.rs](../crates/skim/src/rules/goal.rs) → [store/search.rs:289-370](../crates/skim/src/store/search.rs#L289-L370) mở SQLite FTS5 in-memory và chạy tới **69 truy vấn** cho mỗi lệnh; [review/change_radar.rs](../crates/skim/src/review/change_radar.rs) dùng regex 1–2 dòng trên diff (dễ noise với guard/error handling ngoài ngữ cảnh AST) và nhân bản hàm `words()`.
  - **Ẩn số quyết định:** Tỷ lệ Precision / False-Positive thực tế trên codebase thật hoàn toàn chưa được đo (100% test là fixture do tác giả tự viết).
  - **Phép thử rẻ nhất để chốt:** Chạy `skim radar` và `skim radar change` trên 20–30 commit thực của `ts-outline`, `py-fastapi-template`, `java-petclinic` và gán nhãn tay 50 ứng viên đầu tiên. Nếu precision < 40%, phần heuristic này gây nhiễu nhiều hơn lợi ích và nên loại bỏ hoặc thay bằng query AST chuẩn.

---

## 4. Kiến Trúc Phản Chứng (Counterfactual) & Bộ Máy Loại Bỏ / Di Dời

Nếu biết trước mọi yêu cầu thực tế từ ngày đầu (và không bị trói vào bản Bun đã xóa), kiến trúc gọn nhất đáp ứng đầy đủ nhu cầu là:

1. **Một đường đọc sạch $O(\text{stat})$ + Tách Compute khỏi Commit (`F1`, `F6`):**
   - Đặt `PRAGMA busy_timeout = 5000` ngay trong `Store::new`; thay `init_schema` scratch-DB bằng so sánh `sha256(DDL)` lưu trong bảng `meta` (`O(1)` 1 query).
   - Trong MCP server có `--watch` hoặc `Session`: giữ một **fast-path freshness token** (hash danh sách file từ `git` index mtime + stat các file/config; chỉ chạy `Project::load` + `global_salt` + `merkle` + `build_links` khi có ít nhất 1 file/config đổi hoặc `git` index/HEAD đổi).
   - **Tách hoàn toàn `extract_round`, `with_lsp`, `build_links`, `rank_symbols` ra ngoài `BEGIN IMMEDIATE`:** chỉ lấy write-lock trong vài millisecond để ghi batch rows (kiểm tra `data_version` đầu transaction để retry nếu có writer khác chen ngang).
   - **Loại bỏ / Di dời:** Bỏ scratch in-memory SQLite khi mở DB; bỏ lần `plan_changes` lặp lại khi MCP fallback từ reader sang writer; di dời `with_lsp` ra khỏi SQLite write-lock và tách `lsp_salt` theo từng ngôn ngữ.

2. **Xóa Lớp Mô Phỏng JS/Bun/TS5 (`F2`, `F7`):**
   - Giữ thẳng struct Rust typed cho `RulesConfig`, dùng `enum Evidence` typed cho `FindingFact`, thay `jsre` bằng `regex` (tuyến tính, UTF-8, chống ReDoS; chỉ giữ `regress` nếu rule người dùng dùng lookaround), chuyển `tree-sitter` về `parse()` UTF-8 native, duyệt trực tiếp `sqlparser::ast::Statement`, bỏ `libc::localtime_r` khỏi `skim-core`.
   - Dùng trực tiếp config parser, file matcher, module resolver và libs của `tsrs` (chỉ giữ lại traversal project references + fallback `Node10` nếu benchmark repo thật chứng minh cần).
   - **Loại bỏ:** ~8.000–10.000 LOC (`skim-core/src/{js,jsre,sort}.rs`, `extract/{options,ts5opts,filematch,resolver}.rs`, `model::from_js`, Zod error emulator), 3.3 MB `tslibs`, 10.7 MB Bun JSON fixtures.

3. **Hợp Nhất AST/IR + Một Compiler Owner Duy Nhất Có Giới Hạn RAM (`F3`):**
   - Hợp nhất `stmt` và `taint` lên **một Function IR (`Unit`/`Cfg`) duy nhất** cho mỗi frontend (TS và tree-sitter) và 1 bảng catalog hiệu ứng/sink/entrypoint dùng chung.
   - Không nhân bản `Compiler` sang 3 thread MCP: tách 1 `CompilerHost` duy nhất (hoặc chỉ giữ `Compiler` trên 1 lane có giới hạn byte, drop hẳn `Project` thay vì giữ arena rò rỉ trong `Project.region`). Lưu tóm tắt nhẹ (guard lines, call options, taint summaries) vào `skim.db` để các lệnh đọc (`context`, `explore`, `radar`) không cần khởi động lại `tsrs::Project` chỉ để tìm dòng guard.
   - Phân tầng ngôn ngữ rõ ràng: **Tier 1** (TS/JS, Python, Go, Java, Rust — đủ call graph, flow, taint, có benchmark thực địa) và **Tier 2** (các ngôn ngữ tree-sitter còn lại — chỉ symbols/imports/outline/refs/patterns, dừng duy trì 4 engine semantic/taint không có ground truth).
   - **Loại bỏ:** ~7.000–10.000 LOC raw-AST walker trùng lặp (`taint_ts`/`taint_syntax` phần lặp lại `stmt`, `pattern.rs` `SyntaxProject` thiếu `compile_db`, `config_ast` quét lặp) và 2/3 lượng RAM MCP compiler cache.

4. **Revision Diff Tăng Tiến & Phase-Scoped `run_checks` (`F4`):**
   - Sửa `review/ci.rs` gọi `analyze_change(..., with_findings=true)` **1 lần duy nhất**; truyền `PhaseMask` vào `run_checks` (triage chỉ đọc `store.list_findings()`, audit chỉ chạy `vuln`, prune chỉ chạy `unused:file`, reproduce chỉ chạy phase của rule mục tiêu).
   - Khi build `base-<sha>.db`, clone `.skim/skim.db` hiện tại và chỉ re-index các file nằm trong `git diff` + importer của chúng thay vì checkout/index cold toàn repo.
   - Đặt `GIT_OPTIONAL_LOCKS=0` trong `git.rs` và chia sẻ 1 `Hardened` instance theo session.

5. **Tách Biên Sản Phẩm (`F5`, `F8`):**
   - Loại bỏ `prune --check`/`apply`/`undo` khỏi binary phân tích tĩnh `skim` (hoặc tách thành crate/binary riêng `skim-prune` hỗ trợ cả Linux `bwrap`/container và copy-on-write/symlink `node_modules` thay vì copy ×64).
   - Tách `ops.rs` (4.210 LOC) thành các module theo slice (`ops/{explore,check,review,radar,ask}.rs`), chuẩn hóa `http.rs` (1 `ureq::Agent` pool + `url::server_root` cho cả OSV) và `fsx::write_atomic` + `SQLITE_OPEN_NOFOLLOW` cho mọi file state.

---

## 5. Phản Biện Mạnh Nhất, Bằng Chứng Bác Bỏ (Falsifier) & Điều Kiện Đảo Ngược

| Finding | Phản biện mạnh nhất (Strongest Counterargument) | Bằng chứng bác bỏ hiện tại (Falsifier) | Điều kiện đảo ngược quyết định trong tương lai (Reversal Condition) |
| --- | --- | --- | --- |
| **F1** (Freshness/Lock/BusyTimeout) | Chạy `plan_changes` mỗi lần đọc đảm bảo 100% không bao giờ trả dữ liệu cũ kể cả khi FSEvents rớt event hay repo bị sửa từ ngoài `skim`; `BEGIN IMMEDIATE` đảm bảo atomic. | Đo thực địa trên `ts-outline` và repo 10k file cho thấy p99 MCP `<50 ms` và 0 lỗi `SQLITE_BUSY` khi 4 tiến trình (`watch` + `mcp` + 2× CLI) chạy đồng thời trên code hiện tại. | Không có lý do gì để bỏ `busy_timeout` hay giữ LSP trong SQLite write lock; chỉ riêng full-stat plan có thể giữ nếu toàn repo nhỏ (<500 file) và độ trễ <10 ms. |
| **F2** (Zombie JS/TS5 Layer) | Lớp JS/TS5 đã bảo vệ tuyệt đối quá trình port Rust (0 sai khác ngoài 62 delta kiểm soát) và hỗ trợ sẵn `Node10`/legacy tsconfig + lookaround regex cho người dùng cũ. | Có khách hàng/pipeline production thực sự chia sẻ `.skim/skim.db` giữa bản Bun và Rust, hoặc >20% repo khách hàng thất bại nghiêm trọng nếu chuyển sang resolver TS7 native của `tsrs`. | Chỉ giữ lại từng mảnh cụ thể có bằng chứng thực địa (ví dụ fallback `Node10` hoặc `regress` chỉ bật khi regex có lookaround), không giữ cả runtime `js::Value` toàn codebase. |
| **F3** (8 AST Engines & Arena RAM) | Tách riêng `stmt` và `taint` cho phép tối ưu độ chính xác taint chi tiết (ví dụ đạt 1.000 OWASP với constant folding, collection shapes) mà không làm phức tạp `stmt::Unit`; mỗi worker có `Compiler` giúp 2 reader chạy song song không block nhau. | Đo được trên 3 repo TS/Java/Python thực tế rằng MCP giữ RSS `<400 MB` dưới tải song song, và chi phí bảo trì 4–5 walker/ngôn ngữ không gây bug lệch giữa các phase (thực tế đã lệch: `pattern.rs` quên `compile_db`, `syntax.rs` panic vs `Result`). | Nếu cần giữ độ chính xác taint vượt ngoài `Unit`, chỉ cần mở rộng `Unit` thay vì duy trì 2 bộ phân tích ngôn ngữ; tách `Compiler` dùng chung chỉ đảo ngược nếu `tsrs` trở thành `Send+Sync` với arena giải phóng được theo từng `Program`. |
| **F4** (Base Revision & Monolithic `check`) | Materialize full commit ở `/tmp` đơn giản, an toàn tuyệt đối (kể cả khi `.skim-rules.yaml` hoặc `tsconfig.json` đổi ở base) và độc lập với trạng thái index hiện tại. | Đo `skim ci` trên `ts-outline` và `java-owasp-benchmark` với base commit chưa cache mà tổng thời gian vẫn `<15 s` và không chạy `index_revision` 2 lần. | Nếu `git diff` chạm `tsconfig.json`/lockfile/`.skim-rules.yaml`, tự động fallback về full cold checkout; trường hợp 95% PR chỉ sửa source file dùng diff-seeded clone. |
| **F5** (`prune` & Scope Sprawl) | `prune --check` tạo khác biệt sản phẩm độc đáo ("dead code đã được kiểm chứng bằng test suite trong sandbox") với thiết kế an toàn (`O_NOFOLLOW`, digest lock, undo journal) rất cẩn thận. | Chứng minh người dùng mục tiêu của `skim` chủ yếu chạy trên macOS local không có `node_modules` lớn và chấp nhận công cụ đọc code cũng là test-runner phá hủy. | Nếu tách thành plugin/binary riêng `skim-prune` hỗ trợ Linux sandbox + APFS/overlayfs clone không copy `node_modules`, ý tưởng này hoàn toàn xứng đáng tồn tại ngoài binary lõi. |
| **F6–F8** (LSP / `ops.rs` / I/O) | LSP mặc định tắt (`enabled: false`), nên lỗi deadlock/cold-start chỉ ảnh hưởng người bật; `ops.rs` gộp 1 file giúp dễ đọc luồng từ trên xuống. | Chứng minh `lsp.enabled: true` trên 1 repo Rust/Java thực tế (với `rust-analyzer`/`jdtls`) hoàn thành indexing + 10 lệnh `refs` dưới 5 giây mà không treo pipe hay timeout. | Không có điều kiện nào biện minh cho việc nuốt lỗi pipe, quên `url::server_root` ở OSV, hay ghi non-atomic lên config người dùng. |

---

## 6. Những Phần Được Minh Oan (`JUSTIFIED_DIVERGENCE`) & Phần Cách Ly (`QUARANTINED_SCAFFOLD`)

### A. Được minh oan — Nền tảng tốt cần giữ nguyên (`JUSTIFIED_DIVERGENCE`)

1. **Lớp chứng cứ xác thực & trạng thái claim (`cite.rs` + `slice/claims.rs` — spec M1/M2):**
   - [cite.rs](../crates/skim/src/cite.rs) làm 1 reader duy nhất kiểm tra đường dẫn nằm trong project + `O_NOFOLLOW` + khớp `sha256` với snapshot index + xác nhận symbol thực sự được khai báo ở khoảng dòng đó. [claims.rs](../crates/skim/src/slice/claims.rs) tách rạch ròi `Support` (chỉ hạ bởi khoảng trống dữ liệu thật như unresolved call, value read, depth cut, route tie) khỏi điểm confidence hay phán đoán AI.
   - *Vì sao không phải lỗi:* Độ phức tạp nhìn thấy được giải quyết trực tiếp bài toán cốt lõi của coding agent (chống trích dẫn ảo giác/lệch dòng khi file vừa đổi).
2. **Merkle + `interface_hash` + NUL package group nodes ([merkle.rs](../crates/skim-core/src/merkle.rs#L101-L206), [layout.rs](../crates/skim/src/lang/layout.rs)):**
   - Giải quyết bài toán $O(n^2)$ cạnh trong cùng package (Go/Java/C#/Kotlin) xuống $O(n)$ và giảm thời gian sửa body file cốt lõi (`history.ts` có 1.750 importer trong `ts-outline`) từ `26.6 s` xuống `446 ms`.
3. **Differential Property Testing & Virtual-Clock Watcher (`a-testing`: [testgen.rs](../crates/skim/src/testgen.rs), [tests/incremental.rs](../crates/skim/tests/incremental.rs), `watch::Host`):**
   - So sánh trực tiếp incremental index với fresh index dưới chuỗi thao tác ngẫu nhiên (rename, swap, restored mtime, competing writer, mid-extraction edit) kèm delta-debugging shrinking. Đây là chuẩn mực kiểm thử cực tốt cần giữ làm chốt chặn khi refactor `F1`–`F4`.
4. **Ranh giới 3 crate (`skim`, `skim-core`, `skim-grammars` — [j-modularity.md](specs/j-modularity.md)):**
   - Từ chối xé nhỏ thành 15 micro-crate là quyết định tỉnh táo (chỉ cần dọn sạch `js.rs`/`libc` khỏi `skim-core`).

### B. Cách ly được chấp nhận tạm thời nhưng cần kiểm soát (`QUARANTINED_SCAFFOLD`)

1. **System-1 (`decide/provider.rs`, `decide/ask.rs` — spec C):** Cách ly chặt sau cờ CLI `--system1`, bị cấm trong repo config và MCP, không bao giờ đổi exit code/gate/confidence, có redaction + host/key isolation tốt. **Nhưng** đang nhắm vào API chưa phổ biến/chưa từng test live (`openai` `/v1/decisions` model `gpt-6-luna`, `jev` không có host công khai) và để lại bảng `verdicts` trong `skim.db` với PK chỉ là `finding_id` (ghi đè khi đổi model, không bao giờ dọn rác). Nên giữ trạng thái experimental/feature-flagged, không để nó phình thêm vào `ops.rs` và `skim.db`.
2. **Embeddings ([embed/mod.rs](../crates/skim/src/embed/mod.rs) — spec L):** Cách ly rất sạch trong `.skim/vectors.db` riêng (không bao giờ mở nếu không truyền `--embed`), có cơ chế staging bảng `next` và atomic swap tốt. Tuy nhiên brute-force load toàn bảng vector vào RAM ở mọi lần `discover --embed` (không lọc `WHERE file ...` trong SQL) sẽ nghẽn ở repo >100k symbols; hiện không gây hại cho luồng mặc định nên xếp `QUARANTINED_SCAFFOLD`.
3. **Local Telemetry ([telemetry.rs](../crates/skim/src/telemetry.rs) — spec K), SCIP Export ([export/scip.rs](../crates/skim/src/export/scip.rs)), HTML Report ([report/](../crates/skim/src/report/)):** Đều tắt mặc định hoặc chạy theo lệnh CLI độc lập, không đánh thuế lên hot path (chỉ cần loại bỏ bản JS transpile trùng lặp `layout_js.rs` nếu giữ `report`).

---

## 7. Thứ Tự Quyết Định Ưu Tiên & Kịch Bản Sức Chịu Đựng Theo Từng Slice

### Quyết định ưu tiên (khó đảo ngược nhất / đòn bẩy cao nhất đứng trước)

1. **[P0 — Trước khi commit nhánh A–M] Đóng băng bề mặt tính năng & quyết định biên giới sản phẩm (`F5`, `F10`):**
   - Tách hoặc loại bỏ `prune` (macOS-only sandbox test runner) khỏi binary lõi `skim`.
   - Không merge `radar`/`change_radar` hay `decide` (`gpt-6-luna`/`jev`) vào phát hành chính trước khi có đo đạc FP/FN thực địa (cho `radar`) và tách khỏi `ops.rs`/schema lõi.
2. **[P0 — Sửa nền móng concurrency & hot-path] Phẫu thuật `Store` + `index_workspace` + `mcp` (`F1`, `F6`):**
   - Thêm `PRAGMA busy_timeout` cho `.skim/skim.db`; thay scratch-DB `init_schema` bằng `sha256(DDL)` trong `meta`.
   - Tách `extract_round`, `with_lsp`, `build_links`, `rank_symbols` ra ngoài `BEGIN IMMEDIATE`.
   - Thêm fast-path freshness (không spawn 3× git + `Project::load` + 4× `list_effects` khi sạch); loại bỏ lần `plan_changes` kép khi MCP reader fallback sang writer.
   - Bổ sung `GIT_OPTIONAL_LOCKS=0` + tái dùng `Hardened`, sửa `skim_check` `readOnlyHint: false`, vá `scan/osv.rs` URL guard + chia sẻ `ureq::Agent` + `fsx::write_atomic` (`F8`, `F9`).
3. **[P1 — Sửa CI & RAM] Sửa `skim ci` build đúp + Giới hạn 1 Compiler owner (`F4`, phần RAM của `F3`):**
   - `review/ci.rs` gọi `analyze_change(..., with_findings=true)` 1 lần; thêm `PhaseMask` cho `run_checks` và diff-seeded revision indexing.
   - Bỏ việc giữ 3 `Compiler` trên 3 thread MCP (rút về 1 owner có trần RAM & drop `Project` sạch sẽ thay vì rò rỉ `Project.region`).
4. **[P2 — Trả nợ di sản kiến trúc] Gỡ lớp giả lập JS/Bun/TS5 & hợp nhất AST/IR (`F2`, `F3`, `F7`):**
   - Giữ typed `RulesConfig`, thay `jsre` bằng `regex` tuyến tính UTF-8, chuyển `tree-sitter` về UTF-8, duyệt thẳng `sqlparser` AST, đánh giá bỏ dần 4.6k LOC shim TS5 (sau khi chạy thử trên 6 repo chuẩn với `tsrs` native).
   - Hợp nhất `taint` lên `stmt::Unit`/`Cfg` và phân tầng ngôn ngữ (Tier 1 có benchmark vs Tier 2 structural-only); tách `ops.rs` và bỏ JSON-pointer mutation stringly-typed trong `packet.rs`.
5. **[P3 — Phục hồi độ tin cậy của Proof] Chạy lại bộ benchmark sạch & đồng bộ tài liệu (`F9`):**
   - Chạy lại `docs/benchmark.md` trên máy rảnh (cùng phiên bản Rust + đối thủ cùng ngày), xóa lỗi self-check `skim check --root .`, gỡ phụ thuộc `node_modules` trong `cargo test --locked`, và sửa các thông tin sai trong `README.md`.

### Kịch Bản Sức Chịu Đựng (Fitness Scenarios Theo Từng Slice)

- **Slice 1 (Freshness & Concurrency):** *Biến số stress:* Monorepo 15.000 file, 2 coding agent gọi MCP song song (`skim_explore` + `skim_check`) trong khi `skim watch` đang chạy và developer lưu 5 file/giây.
  - *Kiến trúc hiện tại:* **Gãy ngay lập tức** — `SQLITE_BUSY` do thiếu `busy_timeout` + `BEGIN IMMEDIATE` giữ khóa nhiều giây; độ trễ đọc vọt lên `>500 ms–2 s` do 3× git + `Project::load` + `filematch` + 4× `list_effects` lặp lại ở cả reader lẫn writer. **Phát hiện quyết định:** `F1`, `F6`.
- **Slice 2 (JS/TS5 Emulation Substrate):** *Biến số stress:* Repo có file lớn (1–5 MB minified/generated) kết hợp regex người dùng phức tạp trong `.skim-rules.yaml`, hoặc nâng cấp `tsrs` lên bản stable mới hơn.
  - *Kiến trúc hiện tại:* **Treo CPU / vỡ bản build** — `regress` backtracking gây ReDoS, `jsre::replace_with` cấp phát $O(M\cdot N)$ UTF-16, và 4.6k LOC shim ép `tsrs` về TS5.9.3 gãy ngay khi nội bộ `tsrs` thay đổi API. **Phát hiện quyết định:** `F2`.
- **Slice 3 (Multi-Engine AST & Compiler RAM):** *Biến số stress:* Dự án TypeScript multi-tsconfig (giống `ts-outline` ×3 ≈ 8.000 file TS) chạy phiên MCP dài 2 giờ xen kẽ `context`, `slice`, `check`.
  - *Kiến trúc hiện tại:* **Bùng nổ RAM (OOM / swap thrash)** — 3 worker MCP mỗi worker giữ bản sao `Compiler` + bump arena `Project.region` rò rỉ theo vòng reload vượt xa mức `1.33 GB` đã đo ở 2.836 file. **Phát hiện quyết định:** `F3`.
- **Slice 4 (Blast, CI & Rule Check):** *Biến số stress:* PR chạm 3 file trên monorepo 10.000 file chạy `skim ci --base origin/main` trong GitHub Actions runner 2 vCPU / 7 GB RAM không có warm cache.
  - *Kiến trúc hiện tại:* **Timeout / tốn gấp đôi thời gian CI** — `skim ci` checkout và index cold toàn repo **2 lần liên tiếp**, rồi chạy full checks không cache trên cả base lẫn head. **Phát hiện quyết định:** `F4`, `F9`.
- **Slice 5 (Auxiliary / Prune / Radar / Embed):** *Biến số stress:* Developer chạy `skim prune --check "npm test"` trên repo Next.js có `node_modules` 1.2 GB trên Linux CI hoặc macOS laptop còn 20 GB trống; hoặc chạy `skim discover --embed` trên repo 150k symbols.
  - *Kiến trúc hiện tại:* `prune --check` **từ chối chạy trên Linux**, còn trên macOS **lấp đầy ổ đĩa** (copy 1.2 GB × hàng chục vòng bisect); `discover --embed` tải hàng trăm MB vector vào RAM trên mọi query dù chỉ lọc 1 thư mục nhỏ. **Phát hiện quyết định:** `F5`, `F10`.
- **Slice 6 (Trust, I/O & Proof):** *Biến số stress:* Repo không tin cậy (untrusted OSS repo) có `.git/config` xấu, symlink trong `.skim/skim.db`, `SKIM_OSV_URL` trỏ về endpoint trả lỗi HTML lớn, hoặc chạy `cargo test --locked` trên bản clone sạch không cài Bun.
  - *Kiến trúc hiện tại:* Git hook/filter bị chặn tốt, nhưng `git` vẫn có thể tranh khóa optional lock trên `.git/index`; `skim.db` thiếu `O_NOFOLLOW`; `osv.rs` không kiểm HTTPS/loopback và in body lỗi ra terminal; và `cargo test --locked` **fail 3 test** trên bản clone sạch. **Phát hiện quyết định:** `F8`, `F9`.

---

## 8. Phản Biện Cực Đoan Tận Gốc (Existential First-Principles Reset)

Các mục 1–7 ở trên vẫn mặc nhiên chấp nhận tiền đề gốc của `skim` (*"nên có một binary code-intelligence đa năng như vậy, chỉ cần sửa kiến trúc bên trong"*). Nếu đẩy **First Principles tới mức cực đoan nhất** — tức là chất vấn **chính lý do tồn tại (existential premise)** của mọi quyết định, không cho bất kỳ tính năng hay công sức nào được miễn trừ vì "đã code đẹp rồi" — thì đây là **6 nhát cắt sâu nhất, không khoan nhượng** vào tận xương sống của hệ thống:

### 8.1. Nghịch lý vật lý của tiền đề gốc: "1 đồ thị SQLite thay 12 công cụ" là sự đánh đổi thua cả hai đầu

`skim` tự đặt mục tiêu gộp `srcwalk` + `codegraph` + `Serena` + `aider` + `coderadius` + `dependency-cruiser` + `knip` + `semgrep` + `ast-grep` + `gitleaks` + `trivy/osv` + `cubic` + RAG embeddings + sandboxed pruner vào 1 binary và 1 SQLite DB ([README.md:10-49](../README.md#L10-L49)).

Từ first principles, ngành công nghiệp tách các nhóm này ra **không phải vì lười gộp**, mà vì **bài toán tối ưu vật lý của chúng xung khắc trực diện**:
- **Agent Navigation** cần độ trễ `<20 ms`, chạy được trên file đang gõ dở (syntax lỗi), zero-index hoặc cập nhật theo mili-giây, và **chấp nhận recall gần đúng** vì LLM tự đọc code trả về để sửa hướng.
- **SAST / Unused / Architecture / Blast Gate** cần độ chính xác toàn chương trình, plugin đặc thù từng framework, chịu được batch `10–60 s` trong CI, và **chết vì false positive**.

Khi ép cả 12 bài toán đi chung 1 luồng *refresh-trước-mỗi-lần-đọc*:
- **Đầu Agent bị đánh thuế nặng đến mất lợi thế:** Rust `skim` tốn `136–464 ms` trên MCP và `269 ms` trên CLI (`ts-outline`) với `1.33 GB` RAM — chậm hơn `srcwalk` (`16–86 ms`), chậm hơn `codegraph` (`115 ms`), và thua xa `rg` (`<10 ms`).
- **Đầu SAST/Hygiene vẫn thua công cụ chuyên dụng:** `only-one-tool` precision trên repo thật ở baseline chỉ đạt **20% (`3 TP / 12 FP`)** ([review.json](../bench/results/review.json)), OWASP blind là **`0.031 / 0.040 / 0 / 0`**, còn `unused` không chạy runtime config nên mãi thua hệ sinh thái plugin của `knip`, pattern pack chỉ có 14 rule vs hàng nghìn rule của Semgrep.

> **Câu hỏi cực đoan:** Nếu `skim` chậm hơn công cụ điều hướng chuyên dụng VÀ ít chính xác hơn công cụ phân tích tĩnh chuyên dụng, thì **"1 binary cho mọi thứ"** là lợi thế thật hay chỉ là sự tự huyễn hoặc của người viết tool?

### 8.2. Toàn bộ phần Agent/MCP (14 specs A–M) được xây dựng trên **0 bằng chứng A/B với LLM thật**

Nhìn vào thực tế của [tasks.json](../bench/agent/tasks.json) và [g-agent-bench.md](specs/g-agent-bench.md):
- Toàn bộ 4 repo benchmark cộng với `tasks.json` chỉ có **đúng 27 file tổng cộng** (chưa đến 25 file source bé tí!).
- "Agent" trong benchmark là một **script TypeScript cứng** ([agent.ts](../bench/agent.ts)), không gọi 1 LLM thật nào, đếm token bằng `UTF-16 / 4`.
- **Không hề tồn tại phép đo đối chứng (baseline) giữa:** *(A) LLM thật dùng `skim` MCP* vs *(B) LLM thật chỉ dùng `rg` + `read_file` + LSP có sẵn (`tsserver`/`gopls`/`pyright`) trên repo 3.000+ file*.

Trong khi đó, hệ thống đã đầu tư **1.881 LOC** cho [packet.rs](../crates/skim-core/src/output/packet.rs) (compaction nhiều tầng + JSON Pointer mutation + binary search cắt tiêu đề), `SentSections` (`reuse=true`), và `skim_explore` định tuyến ẩn qua 6 chiến lược — tất cả để tối ưu cho một bài toán tiết kiệm token giả lập, trong khi thực tế:
- Frontier coding agents (Claude Code, Codex, Gemini) có context `200k–1M` tokens, giỏi `rg` + `read_file` cực nhanh;
- Việc nhồi schema 10 MCP tool phức tạp + trạng thái `unchanged since "..."` (dễ hỏng khi agent compact context — chính vì vậy phải mặc định tắt `reuse=false`) có thể **làm agent tệ đi** thay vì tốt lên.

> **Câu hỏi cực đoan:** Có bao nhiêu % trong ~30.000 dòng code chưa commit của `plan-mxswd3vm` đang tối ưu hóa điểm số của một **script tự viết trên 27 file**, thay vì đo xem LLM thật có thực sự giải bug nhanh/đúng hơn không?

### 8.3. Bẫy "Local-Excellence Trap" ở mức điển hình nhất: Rèn áo giáp titan cho con tàu đang thủng đáy

Đây là điểm đau nhất nếu nhìn thẳng vào working tree hiện tại (`192` file sửa, `26` file xóa, `100+` file mới **chưa commit**):
- Chất lượng kỹ thuật cục bộ của các spec mới **cực kỳ cao**: mutation testing, SplitMix64 differential property oracle, delta-debugging shrinker, Seatbelt canary probe + `proc_listallpids` + `renameatx_np`, UTF-16 budget matrix từ 50 đến 1400 bước nhảy 25, redaction + no-redirect + atomic swap bảng `next` cho vector DB.
- **NHƯNG chính sự xuất sắc cục bộ này đang che mắt người làm khỏi các lỗi sơ đẳng ở nền móng:**
  - Database chính `.skim/skim.db` **không có `PRAGMA busy_timeout`** (trong khi `telemetry.db` và `vectors.db` lại có!).
  - [git.rs:81-96](../crates/skim/src/git.rs#L81-L96) viết comment cam kết `"takes no optional lock"` nhưng **quên không set `GIT_OPTIONAL_LOCKS=0`**.
  - `skim ci` build & index cold toàn bộ commit base **2 lần liên tiếp**.
  - Bản thân `skim check --root .` chạy lên chính repo của mình đang **fail với 15 lỗi** (gồm cả false positive trên `@types/node`).
  - `cargo test --locked` **fail 3 test** trên bản clone sạch nếu không tạo symlink `node_modules -> bench/node_modules`.
  - MCP ngốn **`1.33 GB` RAM** mà chưa từng điều tra nguyên nhân ([benchmark.md:663](benchmark.md#L663)).

> **Nhận xét thẳng:** Đây là biểu hiện rõ của *architecture-driven procrastination* — dùng năng lượng kỹ thuật rất mạnh để xây những cơ chế phòng thủ đẹp mắt cho bài toán phụ (`prune` Seatbelt, `gpt-6-luna`, `jev`, `terms`, `radar`), trong khi tránh đối mặt với ca đại phẫu khó chịu ở tầng lõi (bỏ `js::Value`, sửa hot-path đọc, phá vỡ 8 AST walkers, xử lý `tsrs` arena).

### 8.4. Tiêu chuẩn kép về "Epistemic Honesty": Nếu áp dụng chính `Claim::Support` của `skim` lên `skim`

`skim` xây cả một triết lý rất đáng nể trong [cite.rs](../crates/skim/src/cite.rs) và [claims.rs](../crates/skim/src/slice/claims.rs): *không nói quá bằng chứng, thiếu dữ liệu thì ghi rõ `inconclusive`, mâu thuẫn thì ghi `contradicted`*.

Nhưng nếu áp đúng quy tắc đó cho chính tuyên ngôn sản phẩm của `skim`:
- **Taint / OWASP `1.000 / 0.000`:** `status: contradicted (overfit)`. Chạy mù (blind) trên bộ dữ liệu độc lập duy nhất (OWASP Java) chỉ đạt **3.1% SQLi, 4.0% CMDi, 0% XSS, 0% Path Traversal**. Sau khi gài tay đúng các idiom của đề thi OWASP (constant folding, `List→ProcessBuilder`, Java `PrintWriter`), điểm nhảy lên `1.000`. Đó là **học thuộc đề**, không phải bằng chứng năng lực SAST ngoài đời thực (nơi `ts-outline` vẫn bị 4/4 mẫu open-redirect FP).
- **13 / 17 ngôn ngữ (Elixir, Lua, Dart, Swift, Scala, PHP, Ruby, Bash, Kotlin, C/C++ không preprocessor, Rust không expand macro, C#):** `status: inconclusive` — hàng chục nghìn dòng AST branching thủ công nhưng **0 benchmark độ chính xác trên repo thật**.
- **`radar` / `radar change` (~2.367 LOC):** `status: inconclusive` — 0 phép đo precision/noise trên PR thật.
- **`--system1` (`openai` `gpt-6-luna` `/v1/decisions`, `jev`, `subq`):** `status: unverified` — 0 request live từng chạy; đang viết hơn 2.700 LOC (gồm tests) cho một model/endpoint chưa tồn tại công khai hoặc không có tài liệu công khai (`jev`).

### 8.5. `47` chỗ `unsafe` + ghim `tsrs = "=7.1.0-rc.4"` trong một công cụ lẽ ra phải thuần an toàn bộ nhớ

Một công cụ CLI đọc mã nguồn tĩnh viết bằng Rust mà lại mang:
- **47 điểm `unsafe`** trong `crates/skim/src` và `crates/skim-core/src`, trong đó có những chỗ nguy hiểm thực sự chứ không chỉ FFI vô hại:
  - [lang/tree.rs:83,395](../crates/skim/src/lang/tree.rs#L395): `unsafe { std::mem::transmute::<&str, &'static str>(s) }` và ép lifetime của `tree_sitter::Node` (cộng thêm `Box::leak` query vào map toàn cục ở dòng 366).
  - [extract/program.rs:547](../crates/skim/src/extract/program.rs#L547) & `symbols.rs:50-57`: `unsafe { free_unshared_program }` + `NonNull<ProjectChecker>` + swap thread-local `Region` — chỉ để làm việc vòng với **11 crate `tsrs_* = "=7.1.0-rc.4"`** (một bản release candidate chưa ổn định), rồi lại tốn thêm **4.600 LOC shim + 3.3 MB `lib.d.ts`** để ép TS7 giả vờ làm TS5.9.3!
  - [rules/prune_fs.rs](../crates/skim/src/rules/prune_fs.rs) & [prune_sandbox.rs](../crates/skim/src/rules/prune_sandbox.rs): ~25 block `unsafe` gọi thẳng private/deprecated macOS C API (`sandbox_check`, `proc_listallpids`, `renameatx_np`, `fdopendir`).
  - [skim-core/src/js.rs:314-328](../crates/skim-core/src/js.rs#L314-L328): `unsafe { libc::localtime_r }` làm bẩn luôn crate "pure core".
- Cộng thêm [lang/syntax.rs:661-677](../crates/skim/src/lang/syntax.rs#L661-L677) dùng `panic!` khi đọc/parse file lỗi, và [lib.rs:2-9](../crates/skim/src/lib.rs#L2-L9) tắt toàn cục 6 clippy lint cảnh báo độ phức tạp (`too_many_arguments`, `large_enum_variant`, `type_complexity`...) chỉ với lý do `"A faithful port keeps the reference's module layout"`.

> **Sự thật trần trụi:** Đây vẫn đang là **một chương trình TypeScript mặc áo giáp Rust**, chưa phải một hệ thống được thiết kế bằng tư duy Rust bản địa (ownership rõ ràng, kiểu tĩnh từ đầu đến cuối, zero-copy UTF-8, `Send`/`Sync` concurrency thực sự thay vì `Rc`/`RefCell` nhốt trên từng thread rồi nhân bản RAM 3 lần).

### 8.6. Phép thử "Đốt 70% để thắng 10×" (Nuclear First-Principles Reset)

Nếu đặt câu hỏi cực đoan nhất: **"Hôm nay chỉ được giữ lại những thứ mà đối thủ không có hoặc làm kém hơn rõ rệt, và xóa thẳng tay phần còn lại — `skim` còn lại gì?"**

**Thứ thực sự là "vàng" (độc đáo, có moat thật):**
1. **Incremental Fact Graph (Symbols + Calls + Effects + Entrypoints + Cross-service Links + SQL Tables)** với Merkle + `interface_hash` + NUL package group nodes.
2. **Effect Slice / Blast Radius / Contract & Surface View** (câu hỏi *"hàm này chạm DB/queue/HTTP nào?"*, *"sửa hàm này ảnh hưởng entry point / service / test nào?"* — thứ `rg` và LSP thường **không trả lời được**).
3. **Verified Citations + Honest Gap Claims (`cite.rs` + `claims.rs`)** + **Differential Property Testing (`a-testing`)**.

**Thứ nên CẮT THẲNG TAY khỏi binary lõi (~70.000 / 116.000 LOC):**
- Toàn bộ lớp giả lập Bun/JS/TS5 (`js.rs`, `jsre.rs`, `options/resolver/filematch/tslibs` shim, 10.7 MB Bun snapshots) → chuyển sang Rust thuần typed + `regex` tuyến tính + `tsrs` native (hoặc LSP `tsgo`/`vtsls`).
- `prune` (`prune_fs`/`prune_sandbox`) → tách khỏi repo hoặc xóa (sai product category, macOS-only, copy `node_modules` ×64).
- `decide/` (`gpt-6-luna`/`jev`/`subq`) và `embed/` (brute-force RAM scan) → xóa khỏi lõi; để coding agent (vốn chính là LLM) tự suy luận trên evidence tĩnh của `skim`.
- `radar` / `radar change` → đóng băng hoặc xóa cho đến khi chứng minh precision >60% trên repo thật.
- Taint engine 17 ngôn ngữ (~10.000 LOC) + 12 ngôn ngữ tree-sitter không có ground truth → hoặc hạ cấp 12 ngôn ngữ kia về outline/symbol thuần S-expr (<150 dòng/ngôn ngữ), và **thừa nhận không cạnh tranh SAST với Semgrep/CodeQL** mà tập trung thắng tuyệt đối ở *Call/Effect/Service Graph + Blast Radius + Architecture Rules* cho **5 ngôn ngữ Tier-1 (TS/JS, Python, Go, Java, Rust)**.

**Kết quả sau cú cắt 70%:**
- Từ **116k LOC hỗn tạp, 36 lệnh, 1.33 GB RAM, 136–464 ms MCP, 47 `unsafe`** → xuống còn **~30–35k LOC Rust thuần, 8–10 lệnh sắc bén, <150 MB RAM, <20 ms warm read, 0 `SQLITE_BUSY`, gần như 0 `unsafe`**, và có thể chạy **A/B benchmark với LLM thật trên repo thật** để chứng minh giá trị ròng thực sự.
