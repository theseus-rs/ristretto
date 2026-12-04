import java.util.regex.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        // Named groups + backreference
        Pattern p = Pattern.compile("(?<word>\\w+)-\\k<word>");
        Matcher m = p.matcher("foo-foo bar-baz hi-hi");
        Checks.assertTrue(m.find(), "first match");
        Checks.assertEquals(m.group("word"), "foo", "named group 1");
        Checks.assertTrue(m.find(), "second match");
        Checks.assertEquals(m.group("word"), "hi", "named group 2");
        Checks.assertFalse(m.find(), "no third match");

        // Lookahead & lookbehind
        Pattern look = Pattern.compile("(?<=\\$)\\d+(?=\\.\\d{2})");
        Matcher lm = look.matcher("Cost is $42.50 and $7");
        Checks.assertTrue(lm.find(), "lookahead/behind match");
        Checks.assertEquals(lm.group(), "42", "extracted dollars");
        Checks.assertFalse(lm.find(), "no match on $7");

        // Reluctant vs greedy & possessive
        Matcher reluctant = Pattern.compile("<.*?>").matcher("<a><b>");
        Checks.assertTrue(reluctant.find() && reluctant.group().equals("<a>"), "reluctant quantifier");
        Checks.assertFalse(Pattern.compile("a++a").matcher("aaa").matches(), "possessive no backtrack");

        // appendReplacement / appendTail
        Matcher rep = Pattern.compile("\\d+").matcher("x=1, y=20");
        StringBuffer sb = new StringBuffer();
        while (rep.find()) {
            rep.appendReplacement(sb, String.valueOf(Integer.parseInt(rep.group()) * 2));
        }
        rep.appendTail(sb);
        Checks.assertEquals(sb.toString(), "x=2, y=40", "appendReplacement");

        // Invalid syntax throws PatternSyntaxException
        Checks.assertThrows(PatternSyntaxException.class, () -> Pattern.compile("[unclosed"), "PatternSyntaxException");

        System.out.println("API.TEXT.REGEX_PATTERN_MATCHER passed");
    }
}
