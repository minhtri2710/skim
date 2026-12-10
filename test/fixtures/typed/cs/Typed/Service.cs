using Typed.Notify;

namespace Typed {
    public class Service {
        private Sms _sms;
        private INotifier _notifier;

        public void ViaLocal() {
            var email = new Email();
            email.Close();
        }

        public void ViaField() {
            _sms.Close();
        }

        public void ViaInterface() {
            this._notifier.Send("hi");
        }

        public void Untyped(dynamic x) {
            x.Close();
        }
    }
}
