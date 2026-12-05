import support.Checks;

public class Test {
    static class Node { Object value; int[] numbers; Node next; }
    static Node empty() { return null; }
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
        Checks.assertTrue(new NullPointerException().getMessage() == null, "explicit exception without a message");
        Checks.assertEquals("explicit", new NullPointerException("explicit").getMessage(), "explicit message");
        System.out.println("helpful null pointer messages passed");
    }
}
