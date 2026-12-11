import { renderOrderPage } from "./ui/order-page";
import { printBanner } from "./ui/banner";

printBanner();
console.log(renderOrderPage({ id: "o-1", items: [{ sku: "a", cents: 250 }] }));
