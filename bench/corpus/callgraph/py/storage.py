class FileStore:
    def save(self, key: str) -> str:
        return f"file:{key}"


class CacheStore:
    def save(self, key: str) -> str:
        return f"cache:{key}"


def checksum(text: str) -> int:
    return sum(ord(ch) for ch in text)
