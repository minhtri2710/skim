import { Language, Parser, Query, type Tree } from "@vscode/tree-sitter-wasm";
import vscodePkg from "@vscode/tree-sitter-wasm/package.json" with { type: "json" };
import extraPkg from "tree-sitter-wasms/package.json" with { type: "json" };
import luaPkg from "@tree-sitter-grammars/tree-sitter-lua/package.json" with { type: "json" };
import scalaPkg from "tree-sitter-scala/package.json" with { type: "json" };
import type { SyntaxLanguage } from "./registry.ts";
/*
 * The runtime and every grammar are imported with type "file": under bun each import is the file's path in
 * node_modules, and `bun build --compile` embeds the files so that in the binary it is their embedded path.
 * @vscode/tree-sitter-wasm ships the runtime and most grammars; tree-sitter-wasms adds Kotlin, Swift, Dart and
 * Elixir, built for the same runtime ABI range. Lua and Scala come from the grammars' own packages
 * (@tree-sitter-grammars/tree-sitter-lua, ABI 15; tree-sitter-scala, ABI 14; both MIT): the tree-sitter-wasms builds
 * (ABI 13) misparse "function f(x) return g(x) end" and Scala's return, for, while and throw.
 */
import runtimeWasm from "@vscode/tree-sitter-wasm/wasm/tree-sitter.wasm" with { type: "file" };
import bash from "@vscode/tree-sitter-wasm/wasm/tree-sitter-bash.wasm" with { type: "file" };
import csharp from "@vscode/tree-sitter-wasm/wasm/tree-sitter-c-sharp.wasm" with { type: "file" };
import cpp from "@vscode/tree-sitter-wasm/wasm/tree-sitter-cpp.wasm" with { type: "file" };
import go from "@vscode/tree-sitter-wasm/wasm/tree-sitter-go.wasm" with { type: "file" };
import java from "@vscode/tree-sitter-wasm/wasm/tree-sitter-java.wasm" with { type: "file" };
import php from "@vscode/tree-sitter-wasm/wasm/tree-sitter-php.wasm" with { type: "file" };
import python from "@vscode/tree-sitter-wasm/wasm/tree-sitter-python.wasm" with { type: "file" };
import ruby from "@vscode/tree-sitter-wasm/wasm/tree-sitter-ruby.wasm" with { type: "file" };
import rust from "@vscode/tree-sitter-wasm/wasm/tree-sitter-rust.wasm" with { type: "file" };
import dart from "tree-sitter-wasms/out/tree-sitter-dart.wasm" with { type: "file" };
import elixir from "tree-sitter-wasms/out/tree-sitter-elixir.wasm" with { type: "file" };
import kotlin from "tree-sitter-wasms/out/tree-sitter-kotlin.wasm" with { type: "file" };
import swift from "tree-sitter-wasms/out/tree-sitter-swift.wasm" with { type: "file" };
import lua from "@tree-sitter-grammars/tree-sitter-lua/tree-sitter-lua.wasm" with { type: "file" };
import scala from "tree-sitter-scala/tree-sitter-scala.wasm" with { type: "file" };

/** C files use the C++ grammar (the package ships no C grammar; C++ parses nearly all C). */
const GRAMMAR: Record<SyntaxLanguage, string> = {
  python,
  go,
  java,
  rust,
  ruby,
  php,
  csharp,
  cpp,
  c: cpp,
  bash,
  kotlin,
  swift,
  scala,
  dart,
  elixir,
  lua,
};

let runtime: Promise<void> | undefined;
const grammars = new Map<string, Promise<Language>>();
const parsers = new Map<string, Parser>();
const queries = new Map<string, Query>();

/** Loads the runtime and a grammar once per process. */
async function grammar(lang: SyntaxLanguage): Promise<Language> {
  runtime ??= Parser.init({ locateFile: () => runtimeWasm });
  await runtime;
  const file = GRAMMAR[lang];
  let loaded = grammars.get(file);
  if (!loaded) {
    loaded = Language.load(file);
    grammars.set(file, loaded);
  }
  return loaded;
}

/** Loaded grammars for synchronous parsing; load every language a run needs before parsing. */
export interface Grammars {
  parse(lang: SyntaxLanguage, text: string): Tree;
  query(lang: SyntaxLanguage, source: string): Query;
}

export async function loadGrammars(langs: Iterable<SyntaxLanguage>): Promise<Grammars> {
  const loaded = new Map<string, Language>();
  for (const lang of [...new Set(langs)].sort()) loaded.set(GRAMMAR[lang], await grammar(lang));
  const languageOf = (lang: SyntaxLanguage): Language => {
    const l = loaded.get(GRAMMAR[lang]);
    if (!l) throw new Error(`grammar for ${lang} was not loaded`);
    return l;
  };
  return {
    parse(lang, text) {
      const file = GRAMMAR[lang];
      let parser = parsers.get(file);
      if (!parser) {
        parser = new Parser();
        parser.setLanguage(languageOf(lang));
        parsers.set(file, parser);
      }
      const tree = parser.parse(text);
      if (!tree) throw new Error(`tree-sitter could not parse a ${lang} file`);
      return tree;
    },
    query(lang, source) {
      const key = `${GRAMMAR[lang]}\0${source}`;
      let q = queries.get(key);
      if (!q) {
        q = new Query(languageOf(lang), source);
        queries.set(key, q);
      }
      return q;
    },
  };
}

/** Package versions of the grammars, folded into index hashes so a grammar update re-extracts every syntax file. */
export const GRAMMAR_VERSION = `${vscodePkg.version}+${extraPkg.version}+lua${luaPkg.version}+scala${scalaPkg.version}`;
