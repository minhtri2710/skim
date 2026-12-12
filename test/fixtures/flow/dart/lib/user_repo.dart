import 'package:sqlite3/sqlite3.dart';

class UserRepo {
  final Database db;

  UserRepo(this.db);

  String find(String name) {
    final sql = "SELECT * FROM users WHERE name = '$name'";
    db.execute(sql);
    return sql;
  }

  void count(int id) {
    db.execute('SELECT count(*) FROM orders WHERE user_id = ' + id.toString());
  }
}
