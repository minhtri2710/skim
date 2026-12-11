package com.example.corpus;

import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import javax.sql.DataSource;
import org.springframework.stereotype.Repository;

@Repository
public class UserRepository {
    private final DataSource dataSource;

    public UserRepository(DataSource dataSource) {
        this.dataSource = dataSource;
    }

    public List<String> findByName(String name) throws SQLException {
        return run(userQuery(name));
    }

    private String userQuery(String name) {
        return "SELECT email FROM users WHERE name = '" + name + "'";
    }

    private List<String> run(String sql) throws SQLException {
        try (Connection c = dataSource.getConnection(); Statement st = c.createStatement()) {
            ResultSet rs = st.executeQuery(sql);
            return emails(rs);
        }
    }

    public List<String> findByNameSafe(String name) throws SQLException {
        return runWithParam("SELECT email FROM users WHERE name = ?", name);
    }

    private List<String> runWithParam(String sql, String param) throws SQLException {
        try (Connection c = dataSource.getConnection(); PreparedStatement ps = c.prepareStatement(sql)) {
            ps.setString(1, param);
            ResultSet rs = ps.executeQuery();
            return emails(rs);
        }
    }

    private static List<String> emails(ResultSet rs) throws SQLException {
        List<String> out = new ArrayList<>();
        while (rs.next()) {
            out.add(rs.getString(1));
        }
        return out;
    }
}
