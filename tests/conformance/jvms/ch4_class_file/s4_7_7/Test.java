public class Test {
    static Class<?> localClass() {
        class Local {}
        return Local.class;
    }
    public static void main(String[] args) {
        Class<?> c = localClass();
        if (c.getEnclosingClass() != Test.class || c.getEnclosingMethod() == null
                || !"localClass".equals(c.getEnclosingMethod().getName())) {
            throw new AssertionError("EnclosingMethod attribute");
        }
        System.out.println("JVMS.4.7.7 passed");
    }
}
