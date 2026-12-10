import Foundation
import Store

final class App {
    private let store: OrderStore

    init(store: OrderStore) {
        self.store = store
    }

    func run(id: String) -> Int {
        let saved = store.save(id: id)
        return helper(saved)
    }

    private func helper(_ n: Int) -> Int {
        return n + 1
    }
}

func main() {
    App(store: OrderStore()).run(id: "a")
}
