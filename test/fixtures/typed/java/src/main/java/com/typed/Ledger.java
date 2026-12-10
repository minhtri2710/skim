package com.typed;

import org.springframework.jdbc.core.JdbcTemplate;

public class Ledger {
    private final JdbcTemplate store;
    private final Audit audit;

    public Ledger(JdbcTemplate store, Audit audit) {
        this.store = store;
        this.audit = audit;
    }

    public void record(String id) {
        store.update("INSERT INTO ledger (id) VALUES (?)", id);
        audit.update(id);
    }
}

class Audit {
    void update(String id) {}
}
