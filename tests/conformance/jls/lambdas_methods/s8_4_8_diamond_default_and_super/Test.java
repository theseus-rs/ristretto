import support.Checks;

public class Test {
    interface Top {
        default String tag() { return "Top"; }
    }
    interface Left extends Top {
        @Override default String tag() { return "Left"; }
    }
    interface Right extends Top {
        @Override default String tag() { return "Right"; }
    }
    static class Diamond implements Left, Right {
        @Override
        public String tag() {
            return Left.super.tag() + "+" + Right.super.tag();
        }
    }
    static class BaseClass {
        public String tag() { return "BaseClass"; }
    }
    static class ClassWins extends BaseClass implements Left, Right {}

    public static void main(String[] args) {
        Diamond d = new Diamond();
        Checks.assertEquals(d.tag(), "Left+Right", "explicit Interface.super disambiguation");
        Top asTop = d;
        Checks.assertEquals(asTop.tag(), "Left+Right", "dispatch through Top");

        ClassWins cw = new ClassWins();
        Checks.assertEquals(cw.tag(), "BaseClass", "superclass wins over interface defaults");
        Checks.assertEquals(((Left) cw).tag(), "BaseClass", "superclass wins via interface");

        System.out.println("JLS.8.4.8.DIAMOND_DEFAULT_AND_SUPER passed");
    }
}
