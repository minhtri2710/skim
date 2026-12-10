import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { Language, Parser, Query, type Tree } from "@vscode/tree-sitter-wasm";
import type { SyntaxLanguage } from "./registry.ts";

const WASM_DIR = dirname(createRequire(import.meta.url).resolve("@vscode/tree-sitter-wasm"));

/** C files use the C++ grammar (the package ships no C grammar; C++ parses nearly all C). */
const GRAMMAR: Record<SyntaxLanguage, string> = {
  python: "python",
  go: "go",
  java: "java",
  rust: "rust",
  ruby: "ruby",
  php: "php",
  csharp: "c-sharp",
  cpp: "cpp",
  c: "cpp",
  bash: "bash",
};

let runtime: Promise<void> | undefined;
const grammars = new Map<string, Promise<Language>>();
const parsers = new Map<string, Parser>();
const queries = new Map<string, Query>();

/** Loads the runtime and a grammar once per process. */
async function grammar(lang: SyntaxLanguage): Promise<Language> {
  runtime ??= Parser.init({ locateFile: (file: string) => join(WASM_DIR, file) });
  await runtime;
  const name = GRAMMAR[lang];
  let loaded = grammars.get(name);
  if (!loaded) {
    loaded = Language.load(join(WASM_DIR, `tree-sitter-${name}.wasm`));
    grammars.set(name, loaded);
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
      const name = GRAMMAR[lang];
      let parser = parsers.get(name);
      if (!parser) {
        parser = new Parser();
        parser.setLanguage(languageOf(lang));
        parsers.set(name, parser);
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

/** Package version of the grammars, folded into index hashes so a grammar update re-extracts every syntax file. */
export const GRAMMAR_VERSION: string = (createRequire(import.meta.url)("@vscode/tree-sitter-wasm/package.json") as { version: string }).version;
