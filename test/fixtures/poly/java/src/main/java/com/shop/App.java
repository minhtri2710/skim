package com.shop;

import com.shop.repo.OrderRepo;
import java.util.List;

public class App {
    public static void main(String[] args) {
        OrderRepo repo = new OrderRepo();
        repo.save("a");
        List.of(1);
        new App().run();
    }

    void run() {
        helper();
    }

    private void helper() {}
}
