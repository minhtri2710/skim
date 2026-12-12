using Microsoft.Data.SqlClient;

namespace Shop;

public class UserRepo
{
    public string Find(string name)
    {
        var sql = $"SELECT * FROM users WHERE name = '{name}'";
        var cmd = new SqlCommand(sql);
        return sql;
    }

    public void Count(int id)
    {
        var cmd = new SqlCommand("SELECT count(*) FROM orders WHERE user_id = " + id);
    }
}
