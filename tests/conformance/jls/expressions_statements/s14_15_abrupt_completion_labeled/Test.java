import support.Checks;

public class Test {
    public static void main(String[] args) {
        StringBuilder sb = new StringBuilder();
        outer:
        for (int i = 0; i < 3; i++) {
            try {
                sb.append("o").append(i);
                for (int j = 0; j < 3; j++) {
                    try {
                        sb.append("i").append(j);
                        if (i == 0 && j == 1) continue outer;
                        if (i == 1 && j == 0) break outer;
                    } finally {
                        sb.append("F");
                    }
                }
            } finally {
                sb.append("O");
            }
        }
        Checks.assertEquals(sb.toString(), "o0i0Fi1FOo1i0FO", "labeled continue/break through nested finally");

        // Labeled block break through finally
        StringBuilder blk = new StringBuilder();
        block: {
            try {
                blk.append("A");
                if (true) break block;
                blk.append("UNREACHABLE");
            } finally {
                blk.append("B");
            }
            blk.append("AFTER");
        }
        blk.append("C");
        Checks.assertEquals(blk.toString(), "ABC", "labeled block break");

        System.out.println("JLS.14.15.ABRUPT_COMPLETION_LABELED passed");
    }
}
