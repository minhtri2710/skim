import 'package:shelf/shelf.dart';

import 'user_repo.dart';

class UserController {
  final UserRepo repo;

  UserController(this.repo);

  Response find(Request request) {
    final name = request.url.queryParameters['name'] ?? '';
    if (name.isEmpty) {
      return Response.notFound('');
    }
    repo.count(int.parse(request.url.queryParameters['id'] ?? '0'));
    return Response.ok(repo.find(name));
  }
}
