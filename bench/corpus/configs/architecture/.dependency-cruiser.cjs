/** The corpus rules: no cycles, layers ui > domain > infra (no upward imports), no devDependencies from src. */
module.exports = {
  forbidden: [
    { name: "no-circular", severity: "warn", from: {}, to: { circular: true } },
    { name: "layer-domain-not-to-ui", severity: "error", from: { path: "^src/domain/" }, to: { path: "^src/ui/" } },
    { name: "layer-infra-not-up", severity: "error", from: { path: "^src/infra/" }, to: { path: "^src/(ui|domain)/" } },
    { name: "not-to-dev-dep", severity: "error", from: { path: "^src/" }, to: { dependencyTypes: ["npm-dev"] } },
    { name: "no-orphans", severity: "warn", from: { orphan: true, pathNot: ["\\.d\\.ts$", "(^|/)tsconfig\\.json$", "(^|/)\\.[^/]+\\.(js|cjs|mjs|ts|json)$"] }, to: {} },
  ],
  options: {
    doNotFollow: { path: "node_modules" },
    tsPreCompilationDeps: true,
    tsConfig: { fileName: "tsconfig.json" },
  },
};
