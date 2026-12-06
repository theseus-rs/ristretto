import support.Checks;

public class Test {
    static class Node {
        Object value; int[] numbers; Node next; RuntimeException problem; long revision;
        void accept(long bits, double ratio, int index) {}
    }
    static Node empty() { return null; }
    static final Node shared = new Node();
    static Node lookup(int id, int[] indices, long revision) { return null; }
    static void printDetail(Runnable action) {
        try {
            action.run();
            throw new AssertionError("expected VM-generated null pointer exception");
        } catch (NullPointerException ex) {
            System.out.println(ex.getMessage());
        }
    }
    static java.util.List<?> values;
    static Node[] children = new Node[150];
    static Node[][] rows = {children, children};
    static int[] offsets = {3, 4};
    static int childIndex() { return 1; }
    static Object indexed(long revision, double weight, Node[] array, int index) {
        return array[index].value;
    }
    static long[] revisions = {9L, 17L};
    static double scale = 3.5;
    static long revision;
    static int sink;
    static Object result;
    static void expect(String operation, Runnable action) {
        try {
            action.run();
            throw new AssertionError("missing exception for " + operation);
        } catch (NullPointerException ex) {
            String message = ex.getMessage();
            if (message == null || !message.startsWith(operation)) {
                throw new AssertionError(operation + ": " + message);
            }
        }
    }
    public static void main(String[] args) {
        Node n = new Node();
        expect("Cannot read field \"value\"", () -> n.next.value.toString());
        expect("Cannot assign field \"value\"", () -> empty().value = 4);
        expect("Cannot invoke", () -> n.value.toString());
        expect("Cannot read the array length", () -> sink = n.numbers.length);
        expect("Cannot load from int array", () -> sink = n.numbers[0]);
        expect("Cannot store to int array", () -> n.numbers[1] = 2);
        expect("Cannot load from object array", () -> ((Object[]) n.value)[0].toString());
        expect("Cannot store to object array", () -> ((Object[]) n.value)[0] = n);
        expect("Cannot load from long array", () -> result = ((long[]) n.value)[0]);
        expect("Cannot store to long array", () -> ((long[]) n.value)[0] = 1L);
        expect("Cannot load from float array", () -> result = ((float[]) n.value)[0]);
        expect("Cannot store to float array", () -> ((float[]) n.value)[0] = 1.0f);
        expect("Cannot load from double array", () -> result = ((double[]) n.value)[0]);
        expect("Cannot store to double array", () -> ((double[]) n.value)[0] = 3.5);
        expect("Cannot load from byte/boolean array", () -> result = ((boolean[]) n.value)[0]);
        expect("Cannot store to byte/boolean array", () -> ((boolean[]) n.value)[0] = true);
        expect("Cannot load from byte/boolean array", () -> result = ((byte[]) n.value)[0]);
        expect("Cannot store to byte/boolean array", () -> ((byte[]) n.value)[0] = 3);
        expect("Cannot load from char array", () -> result = ((char[]) n.value)[0]);
        expect("Cannot store to char array", () -> ((char[]) n.value)[0] = 'x');
        expect("Cannot load from short array", () -> result = ((short[]) n.value)[0]);
        expect("Cannot store to short array", () -> ((short[]) n.value)[0] = 14);
        expect("Cannot enter synchronized block", () -> { synchronized (n.value) { sink++; } });
        printDetail(() -> result = shared.next.value);
        printDetail(() -> result = empty().value);
        // The receiver stays below two-slot arguments while the JVM evaluates the call.
        printDetail(() -> shared.next.accept((revisions[1] + revisions[0]) << sink,
                -scale / 2.0, (int) (revisions[1] >> 1)));
        printDetail(() -> shared.next.accept(revisions[0] ^ revisions[1],
                (double) revisions[0] - scale, (int) (scale + revisions[1])));
        // Assignment expressions duplicate values around the field or array destination.
        printDetail(() -> result = (shared.next = empty()).value);
        printDetail(() -> result = (children[135] = shared.next).value);
        printDetail(() -> shared.next.accept(shared.revision = revisions[0], scale, 1));
        printDetail(() -> shared.next.accept(revisions[1] = shared.revision, scale, 2));
        printDetail(() -> shared.next.accept(++revisions[0], scale, 3));
        printDetail(() -> shared.next.accept(revision = revisions[1], scale, 4));
        printDetail(() -> {
            long revision = revisions[0];
            double ratio = scale;
            shared.next.accept(revision, ratio, (int) ratio);
        });
        printDetail(() -> result = values.get(3));
        printDetail(() -> result = lookup(1, new int[2], 4L).value);
        printDetail(() -> result = children[125].value);
        printDetail(() -> result = children[sink].value);
        printDetail(() -> result = indexed(1L, 2.0, children, 2));
        printDetail(() -> result = children[sink + 1].value);
        printDetail(() -> result = rows[1][0].value);
        printDetail(() -> result = children[childIndex()].value);
        printDetail(() -> result = children[offsets[0]].value);
        children[1] = new Node();
        printDetail(() -> result = children[1].next.value);
        printDetail(() -> { throw shared.problem; });
        printDetail(() -> result = ((Node) null).value);
        Checks.assertTrue(new NullPointerException().getMessage() == null, "explicit exception without a message");
        Checks.assertEquals("explicit", new NullPointerException("explicit").getMessage(), "explicit message");
        System.out.println("helpful null pointer messages passed");
    }
}
