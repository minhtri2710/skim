package com.example.corpus;

import java.io.IOException;
import org.springframework.stereotype.Service;

@Service
public class ReportService {
    public void archive(String name) throws IOException {
        compress("/var/reports/" + name);
    }

    private void compress(String path) throws IOException {
        Runtime.getRuntime().exec(new String[] {"sh", "-c", "tar czf " + path + ".tgz " + path});
    }

    public void archiveById(int id) throws IOException {
        compressById(id);
    }

    private void compressById(int id) throws IOException {
        Runtime.getRuntime().exec(new String[] {"sh", "-c", String.format("tar czf /var/reports/%d.tgz /var/reports/%d", id, id)});
    }
}
