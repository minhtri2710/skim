package com.shop

import com.shop.store.OrderStore

class App(private val store: OrderStore) {
    fun run(id: String): Int {
        val saved = store.save(id)
        return helper(saved)
    }

    private fun helper(n: Int): Int {
        return n + 1
    }
}

fun main() {
    App(OrderStore()).run("a")
}
