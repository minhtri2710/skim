package com.shop

import com.shop.store.OrderStore

class App(store: OrderStore) {
  def run(id: String): Int = {
    val saved = store.save(id)
    helper(saved)
  }

  private def helper(n: Int): Int = n + 1
}

object Main {
  def main(args: Array[String]): Unit = {
    new App(new OrderStore()).run("a")
  }
}
