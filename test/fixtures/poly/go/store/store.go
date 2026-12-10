package store

type Store struct {
	items []string
}

func New() *Store {
	return &Store{}
}

func (s *Store) Put(item string) {
	s.items = append(s.items, item)
	s.log(item)
}

func (s *Store) log(item string) {}
