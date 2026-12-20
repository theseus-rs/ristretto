import static java.lang.Math.PI;

public class Test {
    static int value = 10;
    int field = 20;

    static class Sub extends Test {
        static int value = 30;
        int field = 40;

        String inspect(int field) {
            return "param=" + field
                + " this=" + this.field
                + " super=" + super.field
                + " staticSub=" + value
                + " staticBase=" + Test.value;
        }
    }

    static class Holder {
        static int x = 77;
    }

    public static void main(String[] args) {
        Sub sub = new Sub();
        int PI = 3; // local shadows static import
        // Obscuring: local `Holder` obscures type `Holder` when unqualified
        int Holder = 5;
        System.out.println(sub.inspect(99));
        System.out.println("shadowPi=" + PI + " realPiGt3=" + (Math.PI > 3.0));
        System.out.println("obscure=" + Holder + ":" + Test.Holder.x);
    }
}
