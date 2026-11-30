public class Test {
    private static int hidden = 19;
    static class Member {
        static int read() { return hidden; }
    }
    public static void main(String[] args) {
        if (Member.read() != 19 || Member.class.getNestHost() != Test.class || !Test.class.isNestmateOf(Member.class)) {
            throw new AssertionError("nestmate metadata");
        }
        System.out.println("JLS.7.7.NESTMATES_PRIVATE_ACCESS passed");
    }
}
