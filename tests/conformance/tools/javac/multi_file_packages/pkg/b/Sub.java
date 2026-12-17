package pkg.b;

import pkg.a.Base;

public class Sub extends Base {
    public Sub(int value) {
        super(value);
    }

    public int quad() {
        return doubled() * 2;
    }
}
