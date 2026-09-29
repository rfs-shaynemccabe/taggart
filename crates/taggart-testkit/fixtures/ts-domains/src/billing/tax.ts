const SALES_TAX_RATES: Record<string, number> = {
  "us-fl": 0.06,
  "us-ny": 0.08875,
  "eu-de": 0.19,
};

export function taxRate(region: string): number {
  return SALES_TAX_RATES[region] ?? 0;
}

export function taxFor(region: string, amount: number): number {
  return Math.round(amount * taxRate(region) * 100) / 100;
}
