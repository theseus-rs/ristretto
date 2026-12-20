import java.util.function.IntUnaryOperator;

public class Test {
    static class Base {
        final int baseVal;
        final int observedDuringBase;

        Base(int baseVal) {
            this.baseVal = baseVal;
            this.observedDuringBase = earlyValue();
        }

        int earlyValue() {
            return -1;
        }
    }

    static class Child extends Base {
        final int preInit;

        Child(int raw) {
            if (raw < 0) {
                throw new IllegalArgumentException("negative");
            }
            IntUnaryOperator scale = x -> x * 3;
            this.preInit = scale.applyAsInt(raw);
            super(raw + 1);
        }

        @Override
        int earlyValue() {
            return preInit;
        }
    }

    public static void main(String[] args) {
        Child c = new Child(7);
        boolean rejected = false;
        try {
            new Child(-2);
        } catch (IllegalArgumentException expected) {
            rejected = true;
        }
        System.out.println("base=" + c.baseVal + " pre=" + c.preInit + " seen=" + c.observedDuringBase + " rej=" + rejected);
    }
}
