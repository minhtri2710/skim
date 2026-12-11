package com.example.callgraph;

public class CacheStore {
    public String save(String key) {
        return "cache:" + key;
    }
}
