import smtplib


def send_email(to, body):
    server = smtplib.SMTP("localhost")
    server.sendmail("noreply@example.invalid", [to], body)
    server.quit()


def send_sms(number, body):
    print("sms", number, body)


def log(msg):
    print("channels", msg)
