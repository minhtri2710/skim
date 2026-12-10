import 'dart:convert';
import 'package:shop/store.dart';

class App {
  final OrderStore store;

  App(this.store);

  int run(String id) {
    final saved = store.save(id);
    return _helper(saved);
  }

  int _helper(int n) {
    return n + jsonEncode(n).length;
  }
}

void main() {
  App(OrderStore()).run('a');
}
