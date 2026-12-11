package main

import "fmt"

type Notifier interface {
	Send(message string)
}

type EmailNotifier struct{}

func (EmailNotifier) Send(message string) {
	fmt.Println("email: " + message)
}

type SmsNotifier struct{}

func (SmsNotifier) Send(message string) {
	fmt.Println("sms: " + message)
}
