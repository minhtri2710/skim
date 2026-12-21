from notify.channels import send_email, send_sms


def notify_user(user, message):
    if user.get("muted"):
        return False
    if user.get("phone"):
        send_sms(user["phone"], message)
    else:
        send_email(user["email"], message)
    return True


def broadcast(users, message):
    sent = 0
    for u in users:
        if notify_user(u, message):
            sent += 1
    return sent


def log(msg):
    print("dispatch", msg)
