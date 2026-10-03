import { defaultRates } from "../pricing/rates.js";

export class Cart {
  constructor() {
    this.items = [];
  }

  total(region) {
    const net = this.items.reduce((sum, price) => sum + price, 0);
    return net * (1 + defaultRates().rateFor(region));
  }
}
