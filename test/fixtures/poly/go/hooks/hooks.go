package hooks

import (
	"database/sql"
	"net/http"
)

var db *sql.DB

func Register(mux *http.ServeMux) {
	mux.HandleFunc("POST /webhooks/payment", handlePayment)
}

func handlePayment(w http.ResponseWriter, r *http.Request) {
	db.Exec("INSERT INTO payments (id) VALUES ($1)", r.FormValue("id"))
	http.Get("https://ledger.example.com/sync")
}
