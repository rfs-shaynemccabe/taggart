import { Invoice } from "./invoice";

export interface Payment {
  invoice: Invoice;
  amount: number;
  paidAt: Date;
}

export class PaymentLedger {
  payments: Payment[] = [];

  recordPayment(invoice: Invoice, amount: number): Payment {
    const payment = { invoice, amount, paidAt: new Date() };
    this.payments.push(payment);
    return payment;
  }

  balanceDue(invoice: Invoice, region: string): number {
    const paid = this.payments.filter((p) => p.invoice === invoice).reduce((sum, p) => sum + p.amount, 0);
    return invoice.total(region) - paid;
  }
}
