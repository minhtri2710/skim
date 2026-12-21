package app;

public class Other {
    public int add(int a, int b) {
        return a - b;
    }

    public int twice(int a) {
        return new Calc().add(a, a);
    }
}
