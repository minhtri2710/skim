namespace Typed.Notify {
    public interface INotifier {
        void Send(string msg);
    }

    public class Email : INotifier {
        public void Send(string msg) {}
        public void Close() {}
    }

    public class Sms : INotifier {
        public void Send(string msg) {}
        public void Close() {}
    }
}
