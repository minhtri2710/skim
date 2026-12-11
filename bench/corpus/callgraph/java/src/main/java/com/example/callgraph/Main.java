package com.example.callgraph;

import static com.example.callgraph.Checksums.checksum;

public class Main {
    static String archive(String key) {
        FileStore store = new FileStore();
        return store.save(key);
    }

    static String remember(String key) {
        CacheStore cache = new CacheStore();
        return cache.save(key);
    }

    static void broadcast(Notifier notifier, String message) {
        notifier.send(message);
    }

    static void alertByEmail(String message) {
        EmailNotifier email = new EmailNotifier();
        email.send(message);
    }

    static int sign(String text) {
        return checksum(text);
    }

    public static void main(String[] args) {
        broadcast(new SmsNotifier(), archive("a") + remember("b") + sign("c"));
        alertByEmail("done");
    }
}
