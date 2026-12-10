package com.typed;

public class Service {
    private final SmsNotifier sms;
    private final Notifier notifier;

    public Service(SmsNotifier sms, Notifier notifier) {
        this.sms = sms;
        this.notifier = notifier;
    }

    public void viaLocal() {
        EmailNotifier email = new EmailNotifier();
        email.close();
    }

    public void viaField() {
        sms.close();
    }

    public void viaInterface() {
        notifier.send("hi");
    }

    public void untyped(Object any) {
        ((Holder) null).get().close();
    }
}
