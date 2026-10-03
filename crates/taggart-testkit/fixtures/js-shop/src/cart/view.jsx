import { Cart } from "./cart.js";

export function CartView({ cart = new Cart() }) {
  return <p>{cart.items.length} items</p>;
}
