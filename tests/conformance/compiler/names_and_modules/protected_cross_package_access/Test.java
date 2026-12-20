import pkg.a.Base;

public class Test extends Base {
    Test(int v) {
        super(v);
    }

    class NestedReader {
        String read() {
            return tag("nested") + ":" + secret;
        }
    }

    String readSibling(Test other) {
        return other.tag("sub") + ":" + other.secret;
    }

    public static void main(String[] args) {
        Test a = new Test(11);
        Test b = new Test(22);
        System.out.println(a.readSibling(b));
        System.out.println(a.new NestedReader().read());
    }
}
