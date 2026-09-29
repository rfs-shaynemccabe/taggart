import { Ledger } from "../billing";
import { Cart } from "./cart";

export interface PaymentService {
  pay(cart: Cart): void;
}

export class Checkout implements PaymentService {
  constructor(private ledger: Ledger) {}

  pay(cart: Cart): void {
    this.ledger.record(cart.total());
  }
}
