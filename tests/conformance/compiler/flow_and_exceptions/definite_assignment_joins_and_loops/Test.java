public class Test {
    final int blankField;

    Test(boolean flag) {
        if (flag) {
            blankField = 10;
        } else {
            blankField = 20;
        }
    }

    Test() {
        this(true);
    }

    static int shortCircuitDa(boolean b) {
        int v;
        if (b && (v = 5) > 0) {
            return v;
        }
        int loopVal;
        do {
            loopVal = 9;
        } while (false);
        int finVal;
        try {
            if (b) {
                return loopVal;
            }
        } finally {
            finVal = 12;
        }
        return finVal + loopVal;
    }

    public static void main(String[] args) {
        System.out.println("ctor=" + new Test().blankField + ":" + new Test(false).blankField);
        System.out.println("da=" + shortCircuitDa(true) + ":" + shortCircuitDa(false));
    }
}
