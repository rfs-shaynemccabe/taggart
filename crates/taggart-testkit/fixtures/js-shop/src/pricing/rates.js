export class RateTable {
  constructor(rates) {
    this.rates = rates;
  }

  rateFor(region) {
    return this.rates[region] ?? 0;
  }
}

export function defaultRates() {
  return new RateTable({ DE: 0.19, FR: 0.2 });
}
