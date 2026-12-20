public class Test {
    // Phase 1 (strict) vs Phase 2 (boxing) vs Phase 3 (varargs)
    static String pick(long x) { return "long"; }
    static String pick(Integer x) { return "Integer"; }
    static String pick(int... xs) { return "varargs"; }

    static String boxVsVarargs(Integer x) { return "boxed"; }
    static String boxVsVarargs(int... xs) { return "varargs"; }

    static String specific(Object o) { return "Object"; }
    static String specific(CharSequence cs) { return "CharSequence"; }
    static String specific(String s) { return "String"; }

    static String arrSpecific(Object[] a) { return "Object[]"; }
    static String arrSpecific(String[] a) { return "String[]"; }

    static String fixedVsVarargs(Object o) { return "fixed"; }
    static String fixedVsVarargs(String... s) { return "varargs"; }

    public static void main(String[] args) {
        System.out.println("p1=" + pick(5));
        System.out.println("p2=" + boxVsVarargs(5));
        System.out.println("p3=" + pick(1, 2));
        System.out.println("spec=" + specific(null));
        System.out.println("arr=" + arrSpecific(null));
        System.out.println("fv=" + fixedVsVarargs("hi"));
    }
}
