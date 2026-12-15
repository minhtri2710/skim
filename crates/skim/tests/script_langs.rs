//! Statement analysis of Lua, Bash and Elixir: flow maps, statement slices and the guards a slice shows, each with the
//! case it must not report.

mod support;

use std::path::{Path, PathBuf};

use support::skim;

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("skim-script-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    std::fs::canonicalize(&root).unwrap()
}

fn out(root: &Path, args: &[&str]) -> String {
    let run = skim(root, args);
    assert_eq!(run.code, 0, "{args:?}: {}", run.stderr);
    run.stdout
}

const LUA: &str = "local M = {}

function M.total(items, mode)
  local sum = 0
  for _, v in ipairs(items) do
    sum = sum + v
  end
  local note = 'x'
  if mode == 'x' then
    return M.round(sum)
  elseif mode == 'y' then
    error('bad mode')
  end
  return sum
end

function M.round(n)
  local r = n + 0.5
  return math.floor(r)
end

return M
";

const BASH: &str = "#!/bin/sh
deploy() {
  local target=\"$1\"
  local note=\"unused\"
  if [ -z \"$target\" ]; then
    exit 2
  fi
  for f in \"$@\"; do
    cp \"$f\" \"$target\"
  done
  url=$(printf '%s' \"$target\" | tr a b)
  curl -s \"$url\"
  return 0
}
deploy \"$1\"
";

const ELIXIR: &str = "defmodule App do
  def run(id, opts) do
    saved = fetch(id)
    unused = opts
    case saved do
      {:ok, v} when v > 1 -> store(v)
      {:error, _} -> raise \"no\"
    end
    id |> String.upcase() |> publish()
  end

  def swap(a, b) do
    a = b
    fetch(a)
  end

  defp fetch(id), do: id
  defp store(v), do: v
  defp publish(v), do: v
end
";

#[test]
fn lua_flow_and_slices_follow_statements() {
    let root = project("lua", &[("lua/orders.lua", LUA)]);
    let flow = out(&root, &["context", "lua/orders.lua:M.total"]);
    for want in [
        "loop L5: for _, v in ipairs(items) do  {reads items; writes _, v; calls ipairs}",
        "decision L9: if mode == 'x' then  {reads mode}",
        "return L10: return M.round(sum)  {reads M, sum; calls M.round}",
        "decision L11: elseif mode == 'y' then  {reads mode}",
        "throw L12: error('bad mode')  {calls error}",
        "return L14: return sum  {reads sum}",
    ] {
        assert!(flow.contains(want), "{want}\n{flow}");
    }
    let slice = out(&root, &["slice", "lua/orders.lua:10", "--intra"]);
    for want in [
        "3 [param] function M.total(items, mode)",
        "5 [control] for _, v in ipairs(items) do",
        "6 [data] sum = sum + v",
        "9 [control] if mode == 'x' then",
        "10 [sink] return M.round(sum)",
    ] {
        assert!(slice.contains(want), "{want}\n{slice}");
    }
    // a local nothing reads stays out of the slice
    assert!(!slice.contains("local note"), "{slice}");
}

#[test]
fn lua_local_shadowing_keeps_the_old_value_in_its_own_initializer() {
    let src = "local function f(a)
  local a = a + 1
  return g(a)
end
";
    let root = project("lua-shadow", &[("lua/s.lua", src)]);
    let slice = out(&root, &["slice", "lua/s.lua:3", "--intra"]);
    assert!(slice.contains("2 [data] local a = a + 1"), "{slice}");
    assert!(slice.contains("1 [param] local function f(a)"), "{slice}");
}

#[test]
fn bash_flow_and_slices_follow_statements() {
    let root = project("bash", &[("sh/run.sh", BASH)]);
    let flow = out(&root, &["context", "sh/run.sh:deploy"]);
    for want in [
        "decision L5: if [ -z \"$target\" ];  {reads target}",
        "throw L6: exit 2  {calls exit}",
        "loop L8: for f in \"$@\";  {writes f}",
        "action L12: curl -s \"$url\"  {reads url; calls curl}",
        "return L13: return 0  {calls return}",
    ] {
        assert!(flow.contains(want), "{want}\n{flow}");
    }
    let slice = out(&root, &["slice", "sh/run.sh:12", "--intra"]);
    for want in [
        "3 [data] local target=\"$1\"",
        "5 [guard] if [ -z \"$target\" ]; then",
        "11 [data] url=$(printf '%s' \"$target\" | tr a b)",
        "12 [sink] curl -s \"$url\"",
    ] {
        assert!(slice.contains(want), "{want}\n{slice}");
    }
    // the loop copies files; it does not feed the curl, and the unused local is not a dependency
    assert!(!slice.contains("cp \"$f\""), "{slice}");
    assert!(!slice.contains("local note"), "{slice}");
}

#[test]
fn elixir_flow_and_slices_follow_clauses_and_pipes() {
    let root = project("elixir", &[("ex/lib/app.ex", ELIXIR)]);
    let flow = out(&root, &["context", "ex/lib/app.ex:App.run"]);
    for want in [
        "action L3: saved = fetch(id)  {reads id; writes saved; calls fetch}",
        "decision L5: case saved  {reads saved}",
        "action L6: store(v)  {reads v; calls store}",
        "throw L7: raise \"no\"  {calls raise}",
        "return L9: id |> String.upcase() |> publish()  {reads id; calls String.upcase, publish}",
    ] {
        assert!(flow.contains(want), "{want}\n{flow}");
    }
    // the clause binds v from the matched value, so the call depends on saved, and on the case that chose the clause
    let slice = out(&root, &["slice", "ex/lib/app.ex:6", "--intra"]);
    for want in [
        "2 [param] def run(id, opts) do",
        "3 [data] saved = fetch(id)",
        "5 [control] case saved do",
    ] {
        assert!(slice.contains(want), "{want}\n{slice}");
    }
    assert!(!slice.contains("unused = opts"), "{slice}");
    // a pipe passes its left side as the first argument
    let piped = out(&root, &["slice", "ex/lib/app.ex:9", "--intra"]);
    assert!(piped.contains("2 [param] def run(id, opts) do"), "{piped}");
    assert!(
        piped.contains("9 [sink] id |> String.upcase() |> publish()"),
        "{piped}"
    );
    // rebinding reads the old value on the right and the new one afterwards
    let swap = out(&root, &["slice", "ex/lib/app.ex:14", "--intra"]);
    assert!(swap.contains("13 [data] a = b"), "{swap}");
    assert!(swap.contains("12 [param] def swap(a, b) do"), "{swap}");
}

#[test]
fn malformed_script_sources_do_not_fail_index_or_check() {
    let root = project(
        "malformed",
        &[
            ("lua/bad.lua", "function f(\n  local x = \n"),
            ("sh/bad.sh", "f() {\n  if [ -z\n"),
            ("ex/bad.ex", "defmodule X do\n  def f(a do\n"),
        ],
    );
    let run = skim(&root, &["index"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let run = skim(&root, &["check"]);
    assert!(run.code == 0 || run.code == 1, "{}", run.stderr);
}
