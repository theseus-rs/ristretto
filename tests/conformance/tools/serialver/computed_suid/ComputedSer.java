import java.io.Serializable;

public class ComputedSer implements Serializable {
    public int id;
    protected String label;
    private transient long ignored;
    private static int counter;

    static {
        counter = 1;
    }

    public ComputedSer(int id, String label) {
        this.id = id;
        this.label = label;
    }

    public String describe() {
        return label + ":" + id + ":" + counter;
    }

    public static class Inner implements Serializable {
        public long value;
    }
}
