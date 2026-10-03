namespace Shop.Billing;

public interface ILedger
{
    void Record(int amount);
}

public sealed class MemoryLedger : ILedger
{
    private int total;

    public void Record(int amount) => total += amount;
}

#if LEGACY_AUDIT
public class AuditTrail
{
}
#endif
