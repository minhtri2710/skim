import os
import sqlite3
import subprocess

from flask import Flask, request

from jobs import archive_report, archive_report_safe
from repo import find_user, find_user_safe

app = Flask(__name__)


def get_db():
    return sqlite3.connect("app.db")


@app.route("/users/search")
def search_users():
    name = request.args.get("name", "")
    cur = get_db().cursor()
    cur.execute("SELECT id, email FROM users WHERE name = '%s'" % name)
    return {"rows": cur.fetchall()}


@app.route("/users/search-safe")
def search_users_safe():
    name = request.args.get("name", "")
    cur = get_db().cursor()
    cur.execute("SELECT id, email FROM users WHERE name = ?", (name,))
    return {"rows": cur.fetchall()}


@app.route("/users/lookup")
def lookup_user():
    return {"rows": find_user(get_db(), request.args.get("name", ""))}


@app.route("/users/lookup-safe")
def lookup_user_safe():
    return {"rows": find_user_safe(get_db(), request.args.get("name", ""))}


@app.route("/ping")
def ping():
    host = request.args.get("host", "")
    status = os.system("ping -c 1 " + host)
    return {"up": status == 0}


@app.route("/ping-safe")
def ping_safe():
    host = request.args.get("host", "")
    done = subprocess.run(["ping", "-c", "1", host], check=False)
    return {"up": done.returncode == 0}


@app.route("/reports/archive", methods=["POST"])
def archive():
    archive_report(request.form["name"])
    return "", 202


@app.route("/reports/archive-safe", methods=["POST"])
def archive_safe():
    archive_report_safe(request.form["name"])
    return "", 202
