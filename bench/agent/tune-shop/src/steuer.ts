// Mehrwertsteuer je Region, in Prozent
const SAETZE: Record<string, number> = { de: 19, at: 20 };

export function berechneSteuer(betrag: number, region: string): number {
  const satz = SAETZE[region] ?? 0;
  return Math.round((betrag * satz) / 100);
}
