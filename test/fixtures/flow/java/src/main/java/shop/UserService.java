package shop;

import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.stereotype.Service;

@Service
public class UserService {
    private final JdbcTemplate jdbcTemplate;

    public UserService(JdbcTemplate jdbcTemplate) {
        this.jdbcTemplate = jdbcTemplate;
    }

    public void rename(String name, int id) {
        StringBuilder sql = new StringBuilder("UPDATE users SET name = '");
        sql.append(name).append("' WHERE id = ").append(id);
        jdbcTemplate.update(sql.toString());
    }
}
