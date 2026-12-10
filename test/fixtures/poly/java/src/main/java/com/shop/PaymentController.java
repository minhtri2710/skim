package com.shop;

import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.kafka.annotation.KafkaListener;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.RequestMapping;
import org.springframework.web.bind.annotation.RestController;

@RestController
@RequestMapping("/api")
public class PaymentController {
    private final JdbcTemplate jdbc;

    public PaymentController(JdbcTemplate jdbc) {
        this.jdbc = jdbc;
    }

    @KafkaListener(topics = "payments.captured")
    public void onPayment(String id) {
        jdbc.update("INSERT INTO ledger (id) VALUES (?)", id);
    }

    @PostMapping("/orders")
    public void create(String id) {
        jdbc.update("INSERT INTO orders (id) VALUES (?) ON CONFLICT DO NOTHING", id);
    }
}
