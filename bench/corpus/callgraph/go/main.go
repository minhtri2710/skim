package main

import (
	"strconv"

	st "example.com/corpus/callgraph/storage"
)

func archive(key string) string {
	var store st.FileStore
	return store.Save(key)
}

func remember(key string) string {
	var cache st.CacheStore
	return cache.Save(key)
}

func broadcast(notifier Notifier, message string) {
	notifier.Send(message)
}

func alertByEmail(message string) {
	email := EmailNotifier{}
	email.Send(message)
}

func sign(text string) int {
	return st.Checksum(text)
}

func main() {
	broadcast(SmsNotifier{}, archive("a")+remember("b")+strconv.Itoa(sign("c")))
	alertByEmail("done")
}
