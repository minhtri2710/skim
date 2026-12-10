from kafka import KafkaConsumer


def run():
    consumer = KafkaConsumer()
    consumer.subscribe(["orders.created", "refunds.requested"])
    for message in consumer:
        print(message)
