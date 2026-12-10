using Shop.Models;
using System;

namespace Shop {
    public class App {
        public void Run(int x) {
            var s = new Store();
            s.Put(x);
            Console.WriteLine(x);
        }
    }
}
