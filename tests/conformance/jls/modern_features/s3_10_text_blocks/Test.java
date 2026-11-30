public class Test {
    public static void main(String[] args) {
        String tb = """
                line1
                line2\s
                a\
                b
                """;
        if (!"line1\nline2 \nab\n".equals(tb)) throw new AssertionError("text block: [" + tb + "]");
        System.out.println("JLS.3.10.TEXT_BLOCKS passed");
    }
}
