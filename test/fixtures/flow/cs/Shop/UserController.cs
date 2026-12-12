using Microsoft.AspNetCore.Mvc;

namespace Shop;

public class UserController
{
    private readonly UserRepo repo = new UserRepo();

    public string Find([FromQuery] string name, [FromQuery] string id)
    {
        if (name == null)
        {
            return "";
        }
        var count = int.Parse(id);
        repo.Count(count);
        return repo.Find(name);
    }
}
