export interface Notifier {
  notify(customerId: string, text: string): Promise<void>;
}

export class HttpNotifier implements Notifier {
  constructor(private readonly baseUrl: string) {}

  async notify(customerId: string, text: string): Promise<void> {
    await fetch(`${this.baseUrl}/customers/${customerId}/messages`, {
      method: "POST",
      body: JSON.stringify({ text }),
    });
  }
}

export const notifier: Notifier = new HttpNotifier("https://notify.internal");
