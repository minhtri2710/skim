import { posix } from "node:path";
import ts from "typescript";
import { parse as parseYaml } from "yaml";

/**
 * Static facts of tool config files (jest, vitest, vite, webpack, rollup, playwright, babel, postcss, eslint,
 * prettier, tsconfig, Nx project.json and nx.json), read from their syntax alone: no config runs and no
 * node_modules is needed. JS/TS configs parse with the TypeScript parser, JSON (with comments) with its JSON parser,
 * YAML rc files through the yaml parser; comments are never read.
 */
export const CONFIG_FILE =
  /(^|\/)([^/]+\.config(\.[\w-]+)*\.([cm]?[jt]s|json)|\.[\w-]+rc(\.(json|ya?ml|[cm]?[jt]s))?|[jt]sconfig(\.[\w-]+)*\.json|project\.json|nx\.json|vitest\.workspace\.[cm]?[jt]s)$/;

export interface ConfigFacts {
  /** Workspace files the config names as entries or setup files. */
  entries: string[];
  /** Packages the config names: imports, requires, plugin and preset names with the tool's shorthands expanded. */
  packages: string[];
}

/** Keys whose values are files the tool loads: Jest and Vitest setup, Jest presets and environments, bundler entries. */
const ENTRY_KEYS = new Set(["setupFiles", "setupFilesAfterEnv", "globalSetup", "globalTeardown", "preset", "testEnvironment", "entry", "input"]);
const EXTENSIONS = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".json"];
/** A bare module specifier, or a lone npm scope ("@nx", which ESLint expands to @nx/eslint-plugin). */
const BARE = /^(@[a-z0-9][\w.-]*\/)?[a-z0-9][\w.-]*(\/[\w.@/-]*)?$|^@[a-z0-9][\w.-]*$/i;

/** The packages a shorthand names in a tool's config: "react" in ESLint is eslint-plugin-react or eslint-config-react. */
const SHORTHANDS: Record<string, readonly string[]> = {
  eslint: ["eslint-plugin", "eslint-config"],
  prettier: ["prettier-plugin"],
  babel: ["babel-preset", "babel-plugin"],
  postcss: ["postcss"],
  rollup: ["rollup-plugin"],
  vite: ["vite-plugin"],
  vitest: ["vite-plugin"],
  jest: ["jest-environment", "jest-runner"],
  stylelint: ["stylelint-config", "stylelint-plugin"],
};

/** Tools whose extensionless rc file (.eslintrc, .babelrc) is JSON or YAML; other rc files (.npmrc, .nvmrc) are not configs. */
const RC_TOOLS = new Set(["eslint", "prettier", "babel", "stylelint", "lintstaged", "mocha", "swc", "postcss", "jest"]);

/** The tool a config file belongs to: ".eslintrc.json" and "eslint.config.mjs" -> "eslint". */
function toolOf(file: string): string {
  return posix.basename(file).replace(/^\./, "").split(".")[0]!.replace(/rc$/, "");
}

function packageName(spec: string): string {
  return spec.split("/").slice(0, spec.startsWith("@") ? 2 : 1).join("/");
}

/** Packages a string may name in a tool's config: the package itself, its shorthand expansions, and a webpack loader. */
function packagesOf(text: string, tool: string): string[] {
  const out: string[] = [];
  // "@nx/esbuild:esbuild" (Nx executor), "plugin:react/recommended" (ESLint), "module:metro-preset" (Babel)
  for (const seg of text.split(":")) {
    if (!BARE.test(seg)) continue;
    const name = packageName(seg);
    out.push(name);
    if (tool === "webpack" && !name.startsWith("@")) out.push(`${name}-loader`);
    if (tool === "babel" && name.startsWith("@babel/")) out.push(`@babel/preset-${name.slice(7)}`, `@babel/plugin-${name.slice(7)}`);
    if (tool === "rollup" && !name.startsWith("@")) out.push(`@rollup/plugin-${name}`);
    if (tool === "vite" || tool === "vitest") if (!name.startsWith("@")) out.push(`@vitejs/plugin-${name}`);
    for (const prefix of SHORTHANDS[tool] ?? []) {
      if (!name.startsWith("@")) out.push(`${prefix}-${name}`);
      else {
        const [scope, rest] = name.split("/");
        out.push(`${scope}/${prefix}`);
        if (rest !== undefined) out.push(`${scope}/${prefix}-${rest}`);
      }
    }
  }
  return out;
}

function parse(file: string, text: string): ts.SourceFile | null {
  const ext = /^\.[\w-]+rc$/.test(posix.basename(file)) ? "" : posix.extname(file);
  if (ext === "" && !RC_TOOLS.has(toolOf(file))) return null;
  if (/^\.[cm]?[jt]s$/.test(ext)) return ts.createSourceFile(file, text, ts.ScriptTarget.Latest, false, /^\.[cm]?ts$/.test(ext) ? ts.ScriptKind.TS : ts.ScriptKind.JS);
  if (ext === ".json" || (ext === "" && /^\s*[{[]/.test(text))) return ts.parseJsonText(file, text);
  if (ext === ".yaml" || ext === ".yml" || ext === "") {
    try {
      return ts.parseJsonText(file, JSON.stringify(parseYaml(text)) ?? "null");
    } catch {
      return null;
    }
  }
  return null;
}

function unwrap(e: ts.Expression): ts.Expression {
  let x = e;
  while (ts.isParenthesizedExpression(x) || ts.isAsExpression(x) || ts.isSatisfiesExpression(x) || ts.isNonNullExpression(x)) x = x.expression;
  return x;
}

function propertyName(n: ts.PropertyName): string | undefined {
  return ts.isIdentifier(n) || ts.isStringLiteralLike(n) ? n.text : undefined;
}

/** The directory of the config itself: __dirname, import.meta.dirname, import.meta.url (in new URL(p, import.meta.url)). */
function isHere(e: ts.Expression): boolean {
  const x = unwrap(e);
  if (ts.isIdentifier(x)) return x.text === "__dirname";
  return ts.isPropertyAccessExpression(x) && ts.isMetaProperty(x.expression) && (x.name.text === "dirname" || x.name.text === "url");
}

/**
 * The paths (relative to the config's directory, "<rootDir>/..." for Jest) an expression may hold: literals, arrays
 * and object values, path.resolve/join with __dirname, require.resolve, new URL(p, import.meta.url), const bindings.
 */
function pathsOf(e: ts.Expression, consts: ReadonlyMap<string, ts.Expression>, depth = 0): string[] {
  if (depth > 8) return [];
  const x = unwrap(e);
  const rec = (y: ts.Expression) => pathsOf(y, consts, depth + 1);
  if (ts.isStringLiteralLike(x)) return [x.text];
  if (isHere(x)) return ["."];
  if (ts.isIdentifier(x)) {
    const c = consts.get(x.text);
    return c ? rec(c) : [];
  }
  if (ts.isArrayLiteralExpression(x)) return x.elements.flatMap((el) => (ts.isSpreadElement(el) ? [] : rec(el)));
  if (ts.isObjectLiteralExpression(x)) {
    return x.properties.flatMap((p) => (ts.isPropertyAssignment(p) ? rec(p.initializer) : ts.isShorthandPropertyAssignment(p) ? rec(p.name) : []));
  }
  if (ts.isConditionalExpression(x)) return [...rec(x.whenTrue), ...rec(x.whenFalse)];
  if (ts.isTemplateExpression(x) && x.head.text === "" && x.templateSpans.length === 1 && isHere(x.templateSpans[0]!.expression)) {
    return [posix.join(".", x.templateSpans[0]!.literal.text)];
  }
  if (ts.isBinaryExpression(x) && x.operatorToken.kind === ts.SyntaxKind.PlusToken) {
    const [l, r] = [rec(x.left), rec(x.right)];
    return l.length === 1 && r.length === 1 ? [l[0]! + r[0]!] : [];
  }
  if (ts.isCallExpression(x) || ts.isNewExpression(x)) {
    const callee = unwrap(x.expression);
    const name = ts.isIdentifier(callee) ? callee.text : ts.isPropertyAccessExpression(callee) ? callee.name.text : "";
    const args = x.arguments ?? [];
    if (name === "resolve" || name === "join") {
      // require.resolve("x") names a path or package; path.resolve and path.join join their segments
      if (ts.isPropertyAccessExpression(callee) && ts.isIdentifier(callee.expression) && callee.expression.text === "require") return args[0] ? rec(args[0]) : [];
      const parts = args.map(rec);
      return parts.every((p) => p.length === 1) ? [posix.join(...parts.map((p) => p[0]!))] : [];
    }
    if (name === "URL" && args.length === 2 && isHere(args[1]!)) return rec(args[0]!);
    if (name === "fileURLToPath" && args[0]) return rec(args[0]);
  }
  return [];
}

/** A config-relative path as a known workspace file: as written, with an extension, as a directory index or Jest preset. */
function fileAt(dir: string, rootDir: string, p: string, known: ReadonlySet<string>): string | null {
  if (p.startsWith("/")) return null;
  const full = posix.normalize(p.startsWith("<rootDir>") ? posix.join(rootDir, p.slice("<rootDir>".length)) : posix.join(dir, p));
  if (full.startsWith("..")) return null;
  const base = full === "." ? "" : full;
  const stems = [base, ...EXTENSIONS.map((e) => base + e), ...["index", "jest-preset"].flatMap((n) => EXTENSIONS.map((e) => posix.join(base, n) + e))];
  return stems.find((f) => known.has(f)) ?? null;
}

/** Entries and packages of one config file; null when it does not parse. */
export function configFacts(file: string, text: string, known: ReadonlySet<string>): ConfigFacts | null {
  const sf = parse(file, text);
  if (!sf) return null;
  const tool = toolOf(file);
  const dir = posix.dirname(file) === "." ? "" : posix.dirname(file);
  const consts = new Map<string, ts.Expression>();
  for (const s of sf.statements) {
    if (!ts.isVariableStatement(s)) continue;
    for (const d of s.declarationList.declarations) if (ts.isIdentifier(d.name) && d.initializer) consts.set(d.name.text, d.initializer);
  }
  const packages = new Set<string>();
  const entryValues: ts.Expression[] = [];
  let rootDir = dir;
  const visit = (n: ts.Node, key: string | undefined): void => {
    if (ts.isStringLiteralLike(n)) {
      for (const p of packagesOf(n.text, tool)) packages.add(p);
      return;
    }
    if (ts.isPropertyAssignment(n) || ts.isShorthandPropertyAssignment(n)) {
      const name = propertyName(n.name);
      // postcss and similar name plugins by key: plugins: { tailwindcss: {}, autoprefixer: {} }
      if (key === "plugins" && name !== undefined) for (const p of packagesOf(name, tool)) packages.add(p);
      const value = ts.isPropertyAssignment(n) ? n.initializer : n.name;
      if (name !== undefined && ENTRY_KEYS.has(name)) entryValues.push(value);
      if (name === "rootDir") {
        const r = pathsOf(value, consts);
        if (r.length === 1) rootDir = posix.normalize(posix.join(dir, r[0]!)).replace(/^\.$/, "");
      }
      if (ts.isPropertyAssignment(n)) visit(n.initializer, name);
      return;
    }
    // an object literal passes its key to its properties; anything else passes nothing on
    ts.forEachChild(n, (c) => visit(c, ts.isObjectLiteralExpression(n) ? key : undefined));
  };
  visit(sf, undefined);
  const entries = new Set<string>();
  for (const v of entryValues) {
    for (const p of pathsOf(v, consts)) {
      const f = fileAt(dir, rootDir, p, known);
      if (f !== null && f !== file) entries.add(f);
    }
  }
  return { entries: [...entries].sort(), packages: [...packages].sort() };
}
