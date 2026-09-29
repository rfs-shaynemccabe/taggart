export interface Ledger {
  record(amount: number): void;
}

export class MemoryLedger implements Ledger {
  entries: number[] = [];

  record(amount: number): void {
    this.entries.push(amount);
  }
}

function audit(ledger: MemoryLedger): number {
  return ledger.entries.length;
}

export const auditCount = audit;
