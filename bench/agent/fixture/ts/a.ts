export function größe(n: number): number {
  return n * 2;
}
export class Svc {
  run(): number {
    return größe(1);
  }
}
export function dup(): number {
  return 1;
}
