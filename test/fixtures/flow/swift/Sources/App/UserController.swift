import Vapor

final class UserController {
    let repo: UserRepo

    init(repo: UserRepo) {
        self.repo = repo
    }

    func find(req: Request) -> String {
        let name = req.query["name"] ?? ""
        if name.isEmpty {
            return ""
        }
        repo.count(Int(req.query["id"] ?? "0") ?? 0)
        return repo.find(name)
    }
}
