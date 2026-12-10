from django.urls import path

from .models import Payment


def refund_webhook(request):
    Payment.objects.update_or_create(event_id=request.POST["id"], defaults={"state": "refunded"})


urlpatterns = [path("webhooks/refund", refund_webhook)]
