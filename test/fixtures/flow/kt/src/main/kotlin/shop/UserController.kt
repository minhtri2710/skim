package shop

import org.springframework.web.bind.annotation.RequestParam
import io.ktor.server.routing.*

class UserController(private val repo: UserRepo) {
    fun find(@RequestParam name: String, @RequestParam id: String): String {
        if (name.isEmpty()) {
            return ""
        }
        repo.count(id.toInt())
        return repo.find(name)
    }
}

fun Route.users(repo: UserRepo) {
    get("/users/{name}") {
        val name = call.parameters["name"]!!
        repo.find(name)
    }
}
