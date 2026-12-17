public enum Operation {
    ADD("+") {
        @Override
        public int apply(int a, int b) {
            return a + b;
        }
    },
    MUL("*") {
        @Override
        public int apply(int a, int b) {
            return a * b;
        }
    };

    private final String symbol;

    Operation(String symbol) {
        this.symbol = symbol;
    }

    public String symbol() {
        return symbol;
    }

    public abstract int apply(int a, int b);

    public static int describe(Operation op) {
        switch (op) {
            case ADD:
                return 1;
            case MUL:
                return 2;
            default:
                return 0;
        }
    }
}
