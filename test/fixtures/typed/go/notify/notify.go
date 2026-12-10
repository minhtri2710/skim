package notify

type Notifier interface {
	Send(msg string)
}

type Email struct{}

func (e *Email) Send(msg string) {}

func (e *Email) Close() {}

type Sms struct{}

func (s *Sms) Send(msg string) {}

func (s *Sms) Close() {}
