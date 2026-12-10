from flask import request


@app.route("/loose")
def loose():
    return execute_raw(request.args["q"])
