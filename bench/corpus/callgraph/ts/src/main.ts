import { EmailNotifier, SmsNotifier, type Notifier } from "./notifier";
import { CacheStore, FileStore, checksum as digest } from "./storage";

export function archive(key: string): string {
  const store: FileStore = new FileStore();
  return store.save(key);
}

export function remember(key: string): string {
  const cache: CacheStore = new CacheStore();
  return cache.save(key);
}

export function broadcast(notifier: Notifier, message: string): void {
  notifier.send(message);
}

export function alertByEmail(message: string): void {
  const email = new EmailNotifier();
  email.send(message);
}

export function sign(text: string): number {
  return digest(text);
}

broadcast(new SmsNotifier(), archive("a") + remember("b") + sign("c"));
alertByEmail("done");
