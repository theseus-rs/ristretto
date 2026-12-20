public class Test {
    public static void main(String[] args) {
        String block = """
                line1
                  indented
                trailing\s
                joined \
                line
                quote:\"\"\"
                """;
        String closingIndent = """
                  a
                    b
                """;
        System.out.println("len=" + block.length());
        System.out.println("block=[" + block.replace("\n", "|") + "]");
        System.out.println("closing=[" + closingIndent.replace("\n", "|") + "]");
    }
}
