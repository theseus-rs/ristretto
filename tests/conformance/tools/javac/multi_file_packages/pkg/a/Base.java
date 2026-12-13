package pkg.a;

public class Base {
    protected final int value;

    public Base(int value) {
        this.value = value;
    }

    public int doubled() {
        return value * 2;
    }
}
