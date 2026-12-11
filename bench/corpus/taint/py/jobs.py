import shlex
import subprocess


def archive_report(name):
    _compress(f"/var/reports/{name}")


def _compress(path):
    subprocess.run(f"tar czf {path}.tgz {path}", shell=True, check=True)


def archive_report_safe(name):
    _compress_quoted(f"/var/reports/{name}")


def _compress_quoted(path):
    quoted = shlex.quote(path)
    subprocess.run(f"tar czf {quoted}.tgz {quoted}", shell=True, check=True)
