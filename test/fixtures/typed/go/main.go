package main

import "example.com/typed/notify"

type App struct {
	sms      *notify.Sms
	notifier notify.Notifier
}

func (a *App) viaReceiver() {
	a.sms.Close()
}

func viaLocal() {
	e := &notify.Email{}
	e.Close()
}

func (a *App) viaInterface() {
	a.notifier.Send("hi")
}

func untyped(x interface{ Close() }) {
	x.Close()
}
