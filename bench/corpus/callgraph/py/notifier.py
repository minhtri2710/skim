from abc import ABC, abstractmethod


class Notifier(ABC):
    @abstractmethod
    def send(self, message: str) -> None: ...


class EmailNotifier(Notifier):
    def send(self, message: str) -> None:
        print(f"email: {message}")


class SmsNotifier(Notifier):
    def send(self, message: str) -> None:
        print(f"sms: {message}")
