/**
 * Generic rules as 'depcruise --init' writes them, for targets without layer rules: cycles, devDependencies from
 * production code, orphans. tsConfig is used when the target has one (--init does the same).
 */
const { existsSync } = require("node:fs");
const { join } = require("node:path");

const tsconfig = join(process.cwd(), "tsconfig.json");

module.exports = {
  forbidden: [
    { name: "no-circular", severity: "warn", from: {}, to: { circular: true } },
    {
      name: "not-to-dev-dep",
      severity: "error",
      from: { path: "^(src|app|lib|server|shared)", pathNot: "\\.(spec|test)\\.(js|mjs|cjs|ts|ls|coffee|litcoffee|coffee\\.md)$" },
      to: { dependencyTypes: ["npm-dev"], dependencyTypesNot: ["type-only"], pathNot: ["node_modules/@types/"] },
    },
    {
      name: "no-orphans",
      severity: "warn",
      from: { orphan: true, pathNot: ["(^|/)[.][^/]+[.](?:js|cjs|mjs|ts|cts|mts|json)$", "[.]d[.]ts$", "(^|/)tsconfig[.]json$", "(^|/)(?:babel|webpack)[.]config[.](?:js|cjs|mjs|ts|cts|mts|json)$"] },
      to: {},
    },
  ],
  options: {
    doNotFollow: { path: ["node_modules"] },
    exclude: { path: "(^|/)(node_modules|\\.git|dist|build|coverage)/" },
    tsPreCompilationDeps: true,
    ...(existsSync(tsconfig) ? { tsConfig: { fileName: tsconfig } } : {}),
  },
};
