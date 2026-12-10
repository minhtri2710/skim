from typing import Protocol


class Notifier(Protocol):
    def send(self, msg: str) -> None: ...


class Email:
    def send(self, msg: str) -> None:
        pass

    def close(self) -> None:
        pass


class Sms:
    def send(self, msg: str) -> None:
        pass

    def close(self) -> None:
        pass
