package com.example.callgraph;

public final class Checksums {
    private Checksums() {}

    public static int checksum(String text) {
        return text.chars().sum();
    }
}
