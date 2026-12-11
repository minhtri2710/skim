export interface Notifier {
  send(message: string): void;
}

export class EmailNotifier implements Notifier {
  send(message: string): void {
    console.log(`email: ${message}`);
  }
}

export class SmsNotifier implements Notifier {
  send(message: string): void {
    console.log(`sms: ${message}`);
  }
}
