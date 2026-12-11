package com.example.corpus;

import java.io.IOException;
import java.sql.SQLException;
import java.util.List;
import java.util.Map;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.RequestParam;
import org.springframework.web.bind.annotation.RestController;

@RestController
public class UserController {
    private final JdbcTemplate jdbc;
    private final UserRepository users;
    private final ReportService reports;

    public UserController(JdbcTemplate jdbc, UserRepository users, ReportService reports) {
        this.jdbc = jdbc;
        this.users = users;
        this.reports = reports;
    }

    @GetMapping("/users/search")
    public List<Map<String, Object>> search(@RequestParam String name) {
        return jdbc.queryForList("SELECT id, email FROM users WHERE name = '" + name + "'");
    }

    @GetMapping("/users/search-safe")
    public List<Map<String, Object>> searchSafe(@RequestParam String name) {
        return jdbc.queryForList("SELECT id, email FROM users WHERE name = ?", name);
    }

    @GetMapping("/users/lookup")
    public List<String> lookup(@RequestParam String name) throws SQLException {
        return users.findByName(name);
    }

    @GetMapping("/users/lookup-safe")
    public List<String> lookupSafe(@RequestParam String name) throws SQLException {
        return users.findByNameSafe(name);
    }

    @GetMapping("/ping")
    public int ping(@RequestParam String host) throws IOException, InterruptedException {
        Process p = Runtime.getRuntime().exec(new String[] {"sh", "-c", "ping -c 1 " + host});
        return p.waitFor();
    }

    @GetMapping("/ping-safe")
    public int pingSafe(@RequestParam String host) throws IOException, InterruptedException {
        Process p = new ProcessBuilder("ping", "-c", "1", host).start();
        return p.waitFor();
    }

    @PostMapping("/reports/{name}/archive")
    public void archive(@PathVariable String name) throws IOException {
        reports.archive(name);
    }

    @PostMapping("/reports/by-id/{id}/archive")
    public void archiveById(@PathVariable String id) throws IOException {
        reports.archiveById(Integer.parseInt(id));
    }
}
