public class Test {
    public static void main(String[] args) {
        // JLS §3.3: Unicode escapes are processed before lexical translation.
        int \u0061lpha = 10;
        int \uuuu0062eta = 20;
        // Even number of backslashes before `u` does NOT form a Unicode escape.
        String rawSlash = "\\u0041";
        // Odd number of backslashes: `\\` + `\u0041` -> `\` + `A`.
        String escapedSlash = "\\\u0041";
        // Non-BMP UTF-16 surrogate pair in string literal.
        String rocket = "\uD83D\uDE80";
        System.out.println("sum=" + (alpha + beta));
        System.out.println("raw=" + rawSlash + " len=" + rawSlash.length());
        System.out.println("esc=" + escapedSlash + " len=" + escapedSlash.length());
        System.out.println("cp=" + rocket.codePointAt(0) + " units=" + rocket.length());
    }
}
