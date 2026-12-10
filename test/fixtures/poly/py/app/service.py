from .db import open_repo
from . import util
import json


def place_order(order):
    repo = open_repo("orders.db")
    repo.save(util.normalize(order))
    return json.dumps({"ok": True})
