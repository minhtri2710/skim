import Foundation
import Vapor

func read(req: Request) -> Data? {
    guard let path = req.query["path"] else {
        return nil
    }
    if let id = Int(path) {
        return FileManager.default.contents(atPath: "/data/\(id)")
    }
    return FileManager.default.contents(atPath: path)
}
