package main

import (
	"fmt"
	"os/exec"
)

func archiveReport(name string) error {
	return compress("/var/reports/" + name)
}

func compress(path string) error {
	return exec.Command("sh", "-c", "tar czf "+path+".tgz "+path).Run()
}

func archiveReportByID(id int) error {
	return compressByID(id)
}

func compressByID(id int) error {
	return exec.Command("sh", "-c", fmt.Sprintf("tar czf /var/reports/%d.tgz /var/reports/%d", id, id)).Run()
}
