from .notify import Email, Notifier, Sms


class Service:
    def __init__(self, notifier: Notifier):
        self.notifier = notifier
        self.sms = Sms()

    def via_local(self):
        email = Email()
        email.close()

    def via_field(self):
        self.sms.close()

    def via_param(self, n: Email):
        n.close()

    def via_interface(self):
        self.notifier.send("hi")


def untyped(x):
    x.close()
