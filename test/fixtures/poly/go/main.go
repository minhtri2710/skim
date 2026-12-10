package main

import (
	"fmt"

	"example.com/shop/store"
)

func main() {
	s := store.New()
	s.Put("a")
	fmt.Println(greet("x"))
}
