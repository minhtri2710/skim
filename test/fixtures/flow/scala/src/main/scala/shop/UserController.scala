package shop

import akka.http.scaladsl.server.Directives._
import play.api.mvc.Request

class UserController(repo: UserRepo) {
  def find(request: Request[String]): String = {
    val name = request.getQueryString("name").getOrElse("")
    if (name.isEmpty) {
      return ""
    }
    repo.count(request.getQueryString("id").getOrElse("0").toInt)
    repo.find(name)
  }
}

object UserRoutes {
  def users(repo: UserRepo) =
    parameter("name") { name =>
      complete(repo.find(name))
    }
}
