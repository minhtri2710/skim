import { dirname, isAbsolute, join, relative, sep } from "node:path";
import ts from "typescript";
import { languageOf } from "../lang/registry.ts";
import { TS_LIB_DIR } from "./tslibs.ts";
import { sortBy } from "../sort.ts";
import type { WorkspaceProject } from "../workspace/workspace.ts";

const DECLARATION_EXT = /\.d\.[mc]?ts$/;
const NO_INPUTS_DIAGNOSTIC = 18003;
/** Options of the inferred program for a project without any tsconfig.json. */
const INFERRED_OPTIONS = { allowJs: true, target: "ESNext", module: "ESNext", moduleResolution: "Bundler", noEmit: true, skipLibCheck: true };

export interface Project {
  /** Absolute real path of the project directory. */
  readonly root: string;
  /** Logical path prefix of the project's files: "" or "<name>/". */
  readonly prefix: string;
  /** TS/JS source files as sorted logical paths. */
  readonly files: readonly string[];
  /** Absolute paths of the tsconfig.json files that define the programs, shallowest first; empty for an inferred program. */
  readonly configs: readonly string[];
  /** Non-source files the programs read from inside the project (ambient .d.ts, tsconfig.json) as sorted logical paths; they affect every file's facts. */
  readonly ambientFiles: readonly string[];
  isProjectFile(file: string): boolean;
  /** Compiler options of the config that owns a project file; does not create the program. */
  options(file: string): ts.CompilerOptions;
  sourceFile(file: string): ts.SourceFile;
  checker(file: string): ts.TypeChecker;
  program(file: string): ts.Program;
  /** Position of the config owning a project file among the programs; files of one program share it. */
  programIndex(file: string): number;
  /**
   * Drops the program owning a file and its checker (the next use creates them again), so a caller going through the
   * files program by program holds one checker at a time. The parsed source files stay shared: a file another program
   * reaches is not parsed again.
   */
  releaseProgram(file: string): void;
  /** Logical path of an absolute file name, or null when it lies outside the project. */
  relPath(fileName: string): string | null;
  /** Absolute path of a logical path of this project. */
  absPath(file: string): string;
  /** Machine-independent path for any file: logical, "node_modules/...", or a lib file name. */
  displayPath(fileName: string): string;
}

function toPosix(p: string): string {
  return sep === "/" ? p : p.split(sep).join("/");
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
 * Options that change a parsed and bound SourceFile: the compiler's own list, which its DocumentRegistry keys on
 * (internal API of the pinned typescript version; checked at load so an upgrade that drops it fails loudly).
 */
const SOURCE_FILE_OPTIONS: readonly string[] = (() => {
  const list = (ts as unknown as { sourceFileAffectingCompilerOptions?: { name: string }[] }).sourceFileAffectingCompilerOptions;
  if (!Array.isArray(list) || list.length === 0) throw new Error(`typescript ${ts.version} no longer exposes sourceFileAffectingCompilerOptions`);
  return list.map((o) => o.name);
})();

/**
 * A compiler host whose parsed source files are shared by every program of a project, like the language
 * service's DocumentRegistry: a file reached from many tsconfigs (a monorepo's packages from each test or
 * sample config) is read and parsed once instead of once per program. The key holds every option the parse
 * depends on, so programs with different targets or module detection never share a file.
 */
function sharingHost(options: ts.CompilerOptions, cache: Map<string, ts.SourceFile>): ts.CompilerHost {
  const host = ts.createCompilerHost(options, true);
  // the default library files skim embeds (TypeScript's own lookup is relative to typescript.js, absent in a binary)
  host.getDefaultLibLocation = () => TS_LIB_DIR;
  host.getDefaultLibFileName = (o) => join(TS_LIB_DIR, ts.getDefaultLibFileName(o));
  // as in tsserver, a referenced project is read from its sources, not from its (usually unbuilt) .d.ts output;
  // createProgram reads this hook from any host, though the public CompilerHost type does not declare it
  (host as ts.CompilerHost & { useSourceOfProjectReferenceRedirect(): boolean }).useSourceOfProjectReferenceRedirect = () => true;
  const parse = host.getSourceFile.bind(host);
  host.getSourceFile = (fileName, languageVersionOrOptions, onError, shouldCreate) => {
    const o = typeof languageVersionOrOptions === "object" ? languageVersionOrOptions : { languageVersion: languageVersionOrOptions };
    const key = JSON.stringify([fileName, o.languageVersion, o.impliedNodeFormat ?? null, o.jsDocParsingMode ?? null, ...SOURCE_FILE_OPTIONS.map((k) => options[k] ?? null)]);
    const cached = shouldCreate ? undefined : cache.get(key);
    if (cached) return cached;
    const sf = parse(fileName, languageVersionOrOptions, onError, shouldCreate);
    if (sf) cache.set(key, sf);
    return sf;
  };
  return host;
}

/**
 * The TypeScript side of one workspace project. Programs come from the discovered tsconfig.json files
 * (each source file belongs to the config in its nearest ancestor directory that lists it, as in tsserver),
 * or from one inferred program over the discovered TS/JS files when the project has no tsconfig.json. Only discovered files are project
 * files, so git-ignored and excluded files never are. Programs are created lazily.
 */
export function loadProject(project: WorkspaceProject, discovered: readonly string[]): Project {
  const { root, prefix } = project;
  const relPath = (fileName: string): string | null => {
    const rel = toPosix(relative(root, fileName));
    return rel.startsWith("../") || rel === ".." || isAbsolute(rel) ? null : prefix + rel;
  };
  const absPath = (file: string): string => {
    if (!file.startsWith(prefix)) throw new Error(`not a file of this project: ${file}`);
    return join(root, file.slice(prefix.length));
  };
  const known = new Set(discovered.map((f) => prefix + f));
  const isSourcePath = (rel: string): boolean => known.has(rel) && languageOf(rel) !== null && !DECLARATION_EXT.test(rel);

  const depth = (config: string | undefined) => (config === undefined ? 0 : toPosix(relative(root, config)).split("/").length);
  // every tsconfig.json, and the configs they reference (a solution config with files: [] names its projects only
  // through references, e.g. tsconfig.app.json), followed transitively; configs outside the project are not read
  const parsedByPath = new Map<string, ts.ParsedCommandLine>();
  const pending = discovered.filter((f) => f === "tsconfig.json" || f.endsWith("/tsconfig.json")).map((f) => join(root, f));
  while (pending.length > 0) {
    const path = pending.pop()!;
    if (parsedByPath.has(path) || relPath(path) === null || !ts.sys.fileExists(path)) continue;
    const parsed = parseTsconfig(path);
    parsedByPath.set(path, parsed);
    for (const ref of parsed.projectReferences ?? []) pending.push(ts.resolveProjectReferencePath(ref));
  }
  const configs = sortBy([...parsedByPath.keys()], (p) => [depth(p), p]);
  const inferredFiles = configs.length > 0 ? [] : discovered.filter((f) => isSourcePath(prefix + f));
  const parsedConfigs =
    configs.length > 0
      ? configs.map((c) => parsedByPath.get(c)!)
      : inferredFiles.length > 0
        ? [ts.parseJsonConfigFileContent({ compilerOptions: INFERRED_OPTIONS, files: inferredFiles }, ts.sys, root)]
        : [];
  // Like tsserver, a file belongs to the config in its nearest ancestor directory that includes it; a file
  // only configs elsewhere include (e.g. via "../src") goes to the shallowest of those.
  const owner = new Map<string, ts.ParsedCommandLine>();
  const rank = new Map<string, number>();
  parsedConfigs.forEach((parsed, i) => {
    const configDir = configs[i] === undefined ? root : dirname(configs[i]!);
    for (const f of parsed.fileNames) {
      const rel = relPath(f);
      if (rel === null || !isSourcePath(rel)) continue;
      const above = !toPosix(relative(configDir, f)).startsWith("../");
      const r = above ? depth(configs[i]) : -1;
      if (!owner.has(rel) || r > rank.get(rel)!) {
        owner.set(rel, parsed);
        rank.set(rel, r);
      }
    }
  });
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
  const sourceFiles = new Map<string, ts.SourceFile>();
  const programOf = (file: string): ts.Program => {
    const parsed = owner.get(file);
    if (!parsed) throw new Error(`not a project file: ${file}`);
    let program = programs.get(parsed);
    if (!program) {
      program = ts.createProgram({ rootNames: parsed.fileNames, options: parsed.options, projectReferences: parsed.projectReferences, host: sharingHost(parsed.options, sourceFiles) });
      programs.set(parsed, program);
    }
    return program;
  };
  const checkers = new Map<ts.Program, ts.TypeChecker>();
  const indexOf = new Map(parsedConfigs.map((p, i) => [p, i]));

  return {
    root,
    prefix,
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
    programIndex(file) {
      const parsed = owner.get(file);
      if (!parsed) throw new Error(`not a project file: ${file}`);
      return indexOf.get(parsed)!;
    },
    releaseProgram(file) {
      const parsed = owner.get(file);
      const program = parsed && programs.get(parsed);
      if (!program) return;
      programs.delete(parsed!);
      checkers.delete(program);
    },
    sourceFile(file) {
      const sf = programOf(file).getSourceFile(absPath(file));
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
    absPath,
    displayPath(fileName) {
      const posix = toPosix(fileName);
      if (dirname(fileName) === TS_LIB_DIR) return posix.slice(posix.lastIndexOf("/") + 1);
      const nm = posix.lastIndexOf("/node_modules/");
      if (nm !== -1) return posix.slice(nm + 1);
      return relPath(fileName) ?? toPosix(relative(root, fileName));
    },
  };
}
