import java.util.*;
public class Test {
    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void main(String[] args) {
        List<String> strs = new ArrayList<String>();
        List raw = strs;
        raw.add(Integer.valueOf(99));
        try {
            String s = strs.get(0);
            throw new AssertionError("expected ClassCastException, got " + s);
        } catch (ClassCastException expected) {}
        System.out.println("JLS.4.6.TYPE_ERASURE_CASTS passed");
    }
}
