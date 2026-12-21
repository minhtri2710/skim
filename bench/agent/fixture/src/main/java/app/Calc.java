package app;

public class Calc {
    public int add(int a, int b) {
        return a + b;
    }

    public double add(double a, double b) {
        return a + b;
    }

    public int add(int a, int b, int c) {
        return add(add(a, b), c);
    }

    public int use() {
        return add(1, 2) + (int) add(1.0, 2.0);
    }
}
