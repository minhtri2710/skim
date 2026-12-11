export class FileStore {
  save(key: string): string {
    return `file:${key}`;
  }
}

export class CacheStore {
  save(key: string): string {
    return `cache:${key}`;
  }
}

export function checksum(text: string): number {
  return [...text].reduce((sum, ch) => sum + ch.charCodeAt(0), 0);
}
