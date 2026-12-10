import requests


def charge(order_id):
    return requests.post("http://payments-service/payments", json={"order": order_id})
