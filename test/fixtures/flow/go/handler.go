package shop

import (
	"database/sql"
	"net/http"
)

type Repo struct {
	db *sql.DB
}

func (r *Repo) Find(id string) error {
	q := "SELECT * FROM items WHERE id = " + id
	_, err := r.db.Exec(q)
	return err
}

type Server struct {
	repo *Repo
}

func (s *Server) Item(w http.ResponseWriter, r *http.Request) {
	id := r.URL.Query().Get("id")
	for i := 0; i < 3; i++ {
		if err := s.repo.Find(id); err == nil {
			break
		}
	}
	w.WriteHeader(200)
}
