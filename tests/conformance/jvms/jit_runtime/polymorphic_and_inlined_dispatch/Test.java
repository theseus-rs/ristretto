public class Test {
    interface Op {
        int apply(int x);
    }

    static class Base implements Op {
        @Override
        public int apply(int x) { return x + 1; }
    }

    static class SubA extends Base {
        @Override
        public int apply(int x) { return x * 2; }
    }

    static class SubB extends Base {
        @Override
        public int apply(int x) { return x ^ 0x55; }
    }

    static class SubC extends Base {
        @Override
        public int apply(int x) { return x - 7; }
    }

    private static int dispatchVirtual(Base b, int x) {
        return b.apply(x);
    }

    private static int dispatchInterface(Op op, int x) {
        return op.apply(x);
    }

    public static void main(String[] args) {
        Base mono = new Base();
        int s1 = 0;
        // Phase 1: monomorphic warm-up
        for (int i = 0; i < 4000; i++) {
            s1 += dispatchVirtual(mono, i & 31);
            s1 += dispatchInterface(mono, i & 31);
        }
        // Phase 2: bimorphic transition
        Base subA = new SubA();
        int s2 = 0;
        for (int i = 0; i < 4000; i++) {
            Base target = ((i & 1) == 0) ? mono : subA;
            s2 += dispatchVirtual(target, i & 31);
            s2 += dispatchInterface(target, i & 31);
        }
        // Phase 3: megamorphic transition
        Base[] all = new Base[] { mono, subA, new SubB(), new SubC() };
        int s3 = 0;
        for (int i = 0; i < 4000; i++) {
            Base target = all[i & 3];
            s3 += dispatchVirtual(target, i & 31);
            s3 += dispatchInterface(target, i & 31);
        }
        System.out.println("MONO:" + s1 + " BI:" + s2 + " MEGA:" + s3);
    }
}
