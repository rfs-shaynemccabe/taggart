export class Cart {
  items: string[] = [];

  total(): number {
    return this.items.length;
  }
}
