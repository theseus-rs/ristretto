public class Test {
    public static class StaticNested {}
    public class InnerMember {}

    public static void main(String[] args) {
        class LocalNamed {}
        Runnable anon = new Runnable() {
            @Override
            public void run() {}
        };
        Object innerLocal = new Test().makeLocal();

        report("TOP", Test.class);
        report("STATIC_NESTED", StaticNested.class);
        report("INNER_MEMBER", InnerMember.class);
        report("LOCAL", LocalNamed.class);
        report("ANON", anon.getClass());
        report("INNER_LOCAL", innerLocal.getClass());
        report("ARRAY_NESTED", StaticNested[].class);
        report("PRIMITIVE", int.class);
    }

    private Object makeLocal() {
        class MethodLocal {}
        return new MethodLocal();
    }

    private static void report(String tag, Class<?> c) {
        Class<?> enc = c.getEnclosingClass();
        java.lang.reflect.Method em = c.getEnclosingMethod();
        System.out.println(tag
                + "|simple=" + c.getSimpleName()
                + "|canon=" + c.getCanonicalName()
                + "|enc=" + (enc == null ? "null" : enc.getName())
                + "|em=" + (em == null ? "null" : em.getName())
                + "|member=" + c.isMemberClass()
                + "|local=" + c.isLocalClass()
                + "|anon=" + c.isAnonymousClass());
    }
}
