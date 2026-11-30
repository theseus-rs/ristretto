public class Test {
    enum Day { MON, TUE, SAT, SUN }
    static int score(Day d) {
        return switch (d) {
            case MON, TUE -> 1;
            case SAT -> { yield 6; }
            case SUN -> 7;
        };
    }
    public static void main(String[] args) {
        if (score(Day.MON) != 1 || score(Day.SAT) != 6 || score(Day.SUN) != 7) throw new AssertionError("switch expr");
        System.out.println("JLS.15.28.SWITCH_EXPRESSIONS passed");
    }
}
