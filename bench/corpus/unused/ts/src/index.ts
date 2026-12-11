import { add } from "./lib/math";
import type { Shape } from "./lib/types";
import { Calculator } from "./lib/calculator";
import { Color } from "./lib/color";
import { parseInput } from "./lib/input";

const shape: Shape = { kind: "square", size: 3 };
const calc = new Calculator();
calc.push(add(shape.size, 1));
console.log(calc.total(), Color.Red, Color.Green, parseInput("4"));

export async function loadPlugin(): Promise<string> {
  const plugin = await import("./plugins/report");
  return plugin.renderReport(calc.total());
}

void loadPlugin();
