using Shop.Billing;

namespace Shop.Checkout
{
    public record Cart(int Total);

    public class CheckoutService
    {
        private readonly ILedger ledger;

        public CheckoutService(ILedger ledger) => this.ledger = ledger;

        public void Pay(Cart cart) => ledger.Record(cart.Total);
    }
}
