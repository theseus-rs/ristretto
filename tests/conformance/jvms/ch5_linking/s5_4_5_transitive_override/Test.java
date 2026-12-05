import pkga.A;
import pkga.C;
import pkgb.B;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        A a = new A();
        B b = new B();
        C c = new C();
        B.Leaf leaf = new B.Leaf();

        // Direct calls in each declaring package:
        Checks.assertEquals(A.callOnA(a), "A", "A on A");
        Checks.assertEquals(A.callOnA(b), "A", "B does not override pkgA.A.secret()");
        Checks.assertEquals(A.callOnA(c), "C", "pkgA.C overrides pkgA.A.secret() across pkgB.B");

        Checks.assertEquals(B.callOnB(b), "B", "B on B");
        Checks.assertEquals(B.callOnB(c), "B", "pkgA.C does NOT override pkgB.B.secret()");

        Checks.assertEquals(C.callOnC(c), "C", "C on C");

        Checks.assertEquals(A.callWidened(b), "A", "inherited package-private method");
        Checks.assertEquals(A.callWidened(c), "C", "public override in declaring package");
        Checks.assertEquals(A.callWidened(leaf), "Leaf", "transitive override through public C.widened");

        // Warm up for JIT devirtualization / vtable consistency:
        for (int i = 0; i < 5000; i++) {
            A target = (i % 3 == 0) ? a : ((i % 3 == 1) ? b : c);
            String expected = (i % 3 == 2) ? "C" : "A";
            if (!expected.equals(A.callOnA(target))) {
                throw new AssertionError("JIT dispatch mismatch at " + i);
            }
            if (!"Leaf".equals(A.callWidened(leaf))) {
                throw new AssertionError("transitive public override mismatch");
            }
            if (!"B".equals(B.callOnB(c))) {
                throw new AssertionError("JIT B.callOnB(c) mismatch");
            }
        }
        System.out.println("JVMS.5.4.5.TRANSITIVE_OVERRIDE passed");
    }
}
