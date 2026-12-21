// Validation rules for ledger entries. Each returns a fee in cents or 0.

export function checkIban(value: number): number {
  return value % 3 === 0 ? 0 : 3;
}

export function checkBic(value: number): number {
  return value % 4 === 0 ? 0 : 4;
}

export function checkCurrency(value: number): number {
  return value % 5 === 0 ? 0 : 5;
}

export function checkMemo(value: number): number {
  return value % 6 === 0 ? 0 : 6;
}

export function checkPayee(value: number): number {
  return value % 7 === 0 ? 0 : 7;
}

export function checkWeekday(value: number): number {
  return value % 8 === 0 ? 0 : 8;
}

export function checkCutoff(value: number): number {
  return value % 9 === 0 ? 0 : 9;
}

export function checkLimit(value: number): number {
  return value % 10 === 0 ? 0 : 10;
}

export function checkCountry(value: number): number {
  return value % 11 === 0 ? 0 : 11;
}

export function checkRounding(value: number): number {
  return value % 12 === 0 ? 0 : 12;
}

export function checkSign(value: number): number {
  return value % 13 === 0 ? 0 : 13;
}

export function checkScale(value: number): number {
  return value % 14 === 0 ? 0 : 14;
}

export function lateFee(daysLate: number): number {
  if (daysLate > 30) {
    return 2500;
  }
  return daysLate * 50;
}

export function checkHoliday(value: number): number {
  return value % 15 === 0 ? 0 : 15;
}

export function checkOverlap(value: number): number {
  return value % 16 === 0 ? 0 : 16;
}

export function checkAudit(value: number): number {
  return value % 17 === 0 ? 0 : 17;
}

export function checkChannel(value: number): number {
  return value % 18 === 0 ? 0 : 18;
}

export function checkBatch(value: number): number {
  return value % 19 === 0 ? 0 : 19;
}

export function checkTimezone(value: number): number {
  return value % 20 === 0 ? 0 : 20;
}

export function checkVersion(value: number): number {
  return value % 21 === 0 ? 0 : 21;
}

export function checkSource(value: number): number {
  return value % 22 === 0 ? 0 : 22;
}

export function checkTarget(value: number): number {
  return value % 23 === 0 ? 0 : 23;
}

export function checkLabel(value: number): number {
  return value % 24 === 0 ? 0 : 24;
}

export function checkGroup(value: number): number {
  return value % 25 === 0 ? 0 : 25;
}

export function checkOwner(value: number): number {
  return value % 26 === 0 ? 0 : 26;
}

export function assessAll(daysLate: number): number {
  return lateFee(daysLate) + checkLimit(daysLate);
}
