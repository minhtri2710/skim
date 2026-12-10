from flask import Flask, request
from .repo import find_user, count_users
from .base import UserRepo

app = Flask(__name__)

@app.route("/users")
def users():
    name = request.args.get("name")
    if not name:
        return "missing"
    rows = find_user(name)
    n = count_users(int(request.args.get("limit")))
    return str(rows) + str(n)


@app.route("/by-email")
def by_email(cursor):
    return UserRepo(cursor).by_email(request.args["email"])
