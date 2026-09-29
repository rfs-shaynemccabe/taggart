import { taxFor } from "./tax";

export interface LineItem {
  sku: string;
  quantity: number;
  unitPrice: number;
}

export class Invoice {
  items: LineItem[] = [];

  add(item: LineItem): void {
    this.items.push(item);
  }

  subtotal(): number {
    return this.items.reduce((sum, item) => sum + item.quantity * item.unitPrice, 0);
  }

  total(region: string): number {
    const subtotal = this.subtotal();
    return subtotal + taxFor(region, subtotal);
  }
}
