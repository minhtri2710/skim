import sqlite3


class Repo:
    def __init__(self, path):
        self.conn = sqlite3.connect(path)

    def save(self, order):
        self._validate(order)
        self.conn.execute("INSERT INTO orders (id) VALUES (?)", (order,))

    def _validate(self, order):
        return order is not None


def open_repo(path):
    return Repo(path)
