package main

import (
	"database/sql"
	"encoding/json"
	"net/http"
	"os/exec"
	"strconv"
)

var db *sql.DB

func searchUsers(w http.ResponseWriter, r *http.Request) {
	name := r.URL.Query().Get("name")
	rows, err := db.Query("SELECT id, email FROM users WHERE name = '" + name + "'")
	writeRows(w, rows, err)
}

func searchUsersSafe(w http.ResponseWriter, r *http.Request) {
	name := r.URL.Query().Get("name")
	rows, err := db.Query("SELECT id, email FROM users WHERE name = $1", name)
	writeRows(w, rows, err)
}

func lookupUser(w http.ResponseWriter, r *http.Request) {
	rows, err := findUser(db, r.URL.Query().Get("name"))
	writeRows(w, rows, err)
}

func lookupUserSafe(w http.ResponseWriter, r *http.Request) {
	rows, err := findUserSafe(db, r.URL.Query().Get("name"))
	writeRows(w, rows, err)
}

func ping(w http.ResponseWriter, r *http.Request) {
	host := r.URL.Query().Get("host")
	err := exec.Command("sh", "-c", "ping -c 1 "+host).Run()
	json.NewEncoder(w).Encode(map[string]bool{"up": err == nil})
}

func pingSafe(w http.ResponseWriter, r *http.Request) {
	host := r.URL.Query().Get("host")
	err := exec.Command("ping", "-c", "1", host).Run()
	json.NewEncoder(w).Encode(map[string]bool{"up": err == nil})
}

func archive(w http.ResponseWriter, r *http.Request) {
	if err := archiveReport(r.FormValue("name")); err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	w.WriteHeader(http.StatusAccepted)
}

func archiveByID(w http.ResponseWriter, r *http.Request) {
	id, err := strconv.Atoi(r.FormValue("id"))
	if err != nil {
		http.Error(w, "bad id", http.StatusBadRequest)
		return
	}
	if err := archiveReportByID(id); err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	w.WriteHeader(http.StatusAccepted)
}

func writeRows(w http.ResponseWriter, rows *sql.Rows, err error) {
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	defer rows.Close()
	w.WriteHeader(http.StatusOK)
}

func main() {
	http.HandleFunc("/users/search", searchUsers)
	http.HandleFunc("/users/search-safe", searchUsersSafe)
	http.HandleFunc("/users/lookup", lookupUser)
	http.HandleFunc("/users/lookup-safe", lookupUserSafe)
	http.HandleFunc("/ping", ping)
	http.HandleFunc("/ping-safe", pingSafe)
	http.HandleFunc("/reports/archive", archive)
	http.HandleFunc("/reports/archive-by-id", archiveByID)
	http.ListenAndServe(":8080", nil)
}
