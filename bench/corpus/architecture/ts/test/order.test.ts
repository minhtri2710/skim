import chalk from "chalk";
import { orderTotal } from "../src/domain/order";

const total = orderTotal({ id: "t", items: [{ sku: "a", cents: 100 }] });
if (total !== 100) throw new Error(chalk.red(`expected 100, got ${total}`));
