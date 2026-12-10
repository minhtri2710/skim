import requests
from celery import shared_task


@shared_task
def notify(order_id):
    requests.post("https://hooks.example.com/notify", json={"id": order_id})
