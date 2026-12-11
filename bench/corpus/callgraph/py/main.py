from notifier import EmailNotifier, Notifier, SmsNotifier
from storage import CacheStore, FileStore
from storage import checksum as digest


def archive(key: str) -> str:
    store: FileStore = FileStore()
    return store.save(key)


def remember(key: str) -> str:
    cache: CacheStore = CacheStore()
    return cache.save(key)


def broadcast(notifier: Notifier, message: str) -> None:
    notifier.send(message)


def alert_by_email(message: str) -> None:
    email = EmailNotifier()
    email.send(message)


def sign(text: str) -> int:
    return digest(text)


if __name__ == "__main__":
    broadcast(SmsNotifier(), archive("a") + remember("b") + str(sign("c")))
    alert_by_email("done")
