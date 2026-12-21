package bank;

public class Fees {
    public long fee(long amount) {
        return amount / 100;
    }

    public long fee(long amount, String tier) {
        if (tier.equals("gold")) {
            return 0;
        }
        return fee(amount);
    }

    public long monthly() {
        return fee(1000L, "basic");
    }
}
