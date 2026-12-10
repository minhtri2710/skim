from sqlalchemy.orm import Session


class Audit:
    def flush(self):
        pass


def save(s: Session, order):
    s.add(order)


def one_candidate(y):
    y.flush()
