public class Test {
    public static class Inner {}
    public static void main(String[] args) {
        if (Inner.class.getDeclaringClass() != Test.class || !Inner.class.isMemberClass()) {
            throw new AssertionError("InnerClasses attribute");
        }
        System.out.println("JVMS.4.7.6 passed");
    }
}
