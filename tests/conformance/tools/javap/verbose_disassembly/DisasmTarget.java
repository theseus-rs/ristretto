public class DisasmTarget {
    private int secret;

    public DisasmTarget(int secret) {
        this.secret = secret;
    }

    public int compute(int delta) {
        return secret + delta;
    }
}
