public class Test {
    interface Left {
        private String prefix() {
            return "L:";
        }
        default String label() {
            return prefix() + "left";
        }
        static String helper() {
            return "static-left";
        }
    }

    interface Right {
        private static String tag() {
            return "R:";
        }
        default String label() {
            return tag() + "right";
        }
    }

    static class Both implements Left, Right {
        @Override
        public String label() {
            return Left.super.label() + "+" + Right.super.label();
        }
    }

    public static void main(String[] args) {
        Both b = new Both();
        System.out.println(b.label() + "|" + Left.helper());
    }
}
