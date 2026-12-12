public class SelfCyclePayload {
    public static Object INSTANCE = new SelfCyclePayload();

    public int tag() {
        return 42;
    }
}
