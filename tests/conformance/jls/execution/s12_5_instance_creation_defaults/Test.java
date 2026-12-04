import java.util.ArrayList;
import java.util.List;
import support.Checks;

public class Test {
    static final List<String> trace = new ArrayList<String>();

    static class Defaults {
        boolean z;
        byte b;
        short s;
        char c;
        int i;
        long j;
        float f;
        double d;
        Object ref;
    }

    static class Base {
        int baseField = record("baseField", 10);
        {
            record("baseInit", 0);
        }

        Base() {
            record("baseCtorStart", 0);
            observe();
            record("baseCtorEnd", 0);
        }

        void observe() {
            trace.add("Base.observe");
        }
    }

    static class Sub extends Base {
        final int blankFinal;
        int subField = record("subField", 42);
        {
            record("subInit", 0);
        }

        Sub() {
            this(7);
            record("subNoArgCtor", 0);
        }

        Sub(int v) {
            super();
            this.blankFinal = v;
            record("subArgCtor", v);
        }

        @Override
        void observe() {
            // During super(), subField is still at default 0 and blankFinal is 0!
            trace.add("Sub.observe:" + subField + ":" + blankFinal);
        }
    }

    static int record(String name, int val) {
        trace.add(name);
        return val;
    }

    public static void main(String[] args) {
        Defaults d = new Defaults();
        Checks.assertFalse(d.z, "boolean default");
        Checks.assertEquals(d.b, 0, "byte default");
        Checks.assertEquals(d.s, 0, "short default");
        Checks.assertEquals(d.c, 0, "char default");
        Checks.assertEquals(d.i, 0, "int default");
        Checks.assertEquals(d.j, 0L, "long default");
        Checks.assertTrue(Float.floatToRawIntBits(d.f) == 0, "float +0.0");
        Checks.assertTrue(Double.doubleToRawLongBits(d.d) == 0L, "double +0.0");
        Checks.assertTrue(d.ref == null, "ref default null");

        Sub sub = new Sub();
        Checks.assertEquals(sub.subField, 42, "subField after ctor");
        Checks.assertEquals(sub.blankFinal, 7, "blankFinal after ctor");
        Checks.assertEquals(
            trace.toString(),
            "[baseField, baseInit, baseCtorStart, Sub.observe:0:0, baseCtorEnd, subField, subInit, subArgCtor, subNoArgCtor]",
            "exact JLS 12.5 creation order"
        );
        System.out.println("JLS.12.5.INSTANCE_CREATION_DEFAULTS passed");
    }
}
