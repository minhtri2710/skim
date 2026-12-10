import { readdirSync, realpathSync } from "node:fs";
import { basename, dirname, isAbsolute, join, relative, sep } from "node:path";
import ts from "typescript";
import { sortBy } from "../sort.ts";

const SKIP_DIRS = new Set(["node_modules", ".git", ".skim"]);
const SOURCE_EXT = /\.(ts|tsx|mts|cts|js|jsx|mjs|cjs)$/;
const DECLARATION_EXT = /\.d\.[mc]?ts$/;
const NO_INPUTS_DIAGNOSTIC = 18003;

export interface Project {
  readonly root: string;
  /** Project source files as sorted root-relative posix paths. */
  readonly files: readonly string[];
  /** Absolute paths of the tsconfig.json files that define the programs, shallowest first. */
  readonly configs: readonly string[];
  /** Non-source files the programs read from inside root (ambient .d.ts, tsconfig.json), sorted; they affect every file's facts. */
  readonly ambientFiles: readonly string[];
  isProjectFile(file: string): boolean;
  /** Compiler options of the config that owns a project file; does not create the program. */
  options(file: string): ts.CompilerOptions;
  sourceFile(file: string): ts.SourceFile;
  checker(file: string): ts.TypeChecker;
  program(file: string): ts.Program;
  /** Root-relative posix path of an absolute file name, or null when it lies outside root. */
  relPath(fileName: string): string | null;
  /** Machine-independent path for any file: root-relative, "node_modules/...", or a lib file name. */
  displayPath(fileName: string): string;
}

function toPosix(p: string): string {
  return sep === "/" ? p : p.split(sep).join("/");
}

function findTsconfigs(root: string): string[] {
  const out: string[] = [];
  const walk = (dir: string): void => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (entry.isDirectory()) {
        if (!SKIP_DIRS.has(entry.name)) walk(join(dir, entry.name));
      } else if (entry.name === "tsconfig.json") {
        out.push(join(dir, entry.name));
      }
    }
  };
  walk(root);
  return sortBy(out, (p) => [toPosix(relative(root, p)).split("/").length, p]);
}

function formatDiagnostics(diagnostics: readonly ts.Diagnostic[]): string {
  return ts.formatDiagnostics(diagnostics, {
    getCanonicalFileName: (f) => f,
    getCurrentDirectory: () => process.cwd(),
    getNewLine: () => "\n",
  });
}

function parseTsconfig(path: string): ts.ParsedCommandLine {
  const read = ts.readConfigFile(path, ts.sys.readFile);
  if (read.error) throw new Error(`cannot read ${path}:\n${formatDiagnostics([read.error])}`);
  const parsed = ts.parseJsonConfigFileContent(read.config, ts.sys, dirname(path), undefined, path);
  const errors = parsed.errors.filter((d) => d.code !== NO_INPUTS_DIAGNOSTIC);
  if (errors.length > 0) throw new Error(`invalid ${path}:\n${formatDiagnostics(errors)}`);
  return parsed;
}

/**
 * Loads every tsconfig.json under root; each project file belongs to the first config (shallowest) that lists it.
 * Programs are created lazily, so listing files and hashing them stays cheap.
 */
export function loadProject(rootDir: string): Project {
  const root = realpathSync(rootDir);
  const relPath = (fileName: string): string | null => {
    const rel = toPosix(relative(root, fileName));
    return rel.startsWith("../") || rel === ".." || isAbsolute(rel) ? null : rel;
  };
  const isSourcePath = (rel: string): boolean =>
    SOURCE_EXT.test(rel) && !DECLARATION_EXT.test(rel) && !rel.split("/").includes("node_modules");

  const owner = new Map<string, ts.ParsedCommandLine>();
  const configs = findTsconfigs(root);
  if (configs.length === 0) throw new Error(`no tsconfig.json found under ${root}`);
  for (const config of configs) {
    const parsed = parseTsconfig(config);
    for (const f of parsed.fileNames) {
      const rel = relPath(f);
      if (rel !== null && isSourcePath(rel) && !owner.has(rel)) owner.set(rel, parsed);
    }
  }
  const files = sortBy([...owner.keys()], (f) => [f]);
  const ambient = new Set<string>();
  for (const config of configs) ambient.add(relPath(config)!);
  for (const parsed of new Set(owner.values())) {
    for (const f of parsed.fileNames) {
      const rel = relPath(f);
      if (rel !== null && !owner.has(rel) && !rel.split("/").includes("node_modules")) ambient.add(rel);
    }
  }
  const ambientFiles = sortBy([...ambient], (f) => [f]);

  const programs = new Map<ts.ParsedCommandLine, ts.Program>();
  const programOf = (file: string): ts.Program => {
    const parsed = owner.get(file);
    if (!parsed) throw new Error(`not a project file: ${file}`);
    let program = programs.get(parsed);
    if (!program) {
      program = ts.createProgram({ rootNames: parsed.fileNames, options: parsed.options, projectReferences: parsed.projectReferences });
      programs.set(parsed, program);
    }
    return program;
  };
  const checkers = new Map<ts.Program, ts.TypeChecker>();

  return {
    root,
    files,
    configs,
    ambientFiles,
    isProjectFile: (file) => owner.has(file),
    options(file) {
      const parsed = owner.get(file);
      if (!parsed) throw new Error(`not a project file: ${file}`);
      return parsed.options;
    },
    program: programOf,
    sourceFile(file) {
      const sf = programOf(file).getSourceFile(join(root, file));
      if (!sf) throw new Error(`source file missing from program: ${file}`);
      return sf;
    },
    checker(file) {
      const program = programOf(file);
      let checker = checkers.get(program);
      if (!checker) {
        checker = program.getTypeChecker();
        checkers.set(program, checker);
      }
      return checker;
    },
    relPath,
    displayPath(fileName) {
      const posix = toPosix(fileName);
      const nm = posix.lastIndexOf("/node_modules/");
      if (nm !== -1) {
        const inNm = posix.slice(nm + 1);
        return inNm.startsWith("node_modules/typescript/lib/") ? basename(posix) : inNm;
      }
      return relPath(fileName) ?? toPosix(relative(root, fileName));
    },
  };
}
