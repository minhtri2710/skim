/** Files imported with type "file" (embedded by bun build --compile): the import is the file's path. */
declare module "*.wasm" {
  const path: string;
  export default path;
}
