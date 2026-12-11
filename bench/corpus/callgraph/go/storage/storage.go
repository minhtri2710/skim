package storage

type FileStore struct{}

func (FileStore) Save(key string) string {
	return "file:" + key
}

type CacheStore struct{}

func (CacheStore) Save(key string) string {
	return "cache:" + key
}

func Checksum(text string) int {
	sum := 0
	for _, ch := range text {
		sum += int(ch)
	}
	return sum
}
