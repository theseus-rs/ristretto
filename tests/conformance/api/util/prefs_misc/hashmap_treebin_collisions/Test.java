import java.util.HashMap;
import java.util.Map;

public class Test {
    static final class CollidingKey implements Comparable<CollidingKey> {
        final int id;
        CollidingKey(int id) { this.id = id; }
        @Override
        public int hashCode() { return 42; }
        @Override
        public boolean equals(Object o) { return (o instanceof CollidingKey) && ((CollidingKey) o).id == this.id; }
        @Override
        public int compareTo(CollidingKey o) { return Integer.compare(this.id, o.id); }
    }

    public static void main(String[] args) {
        Map<CollidingKey, Integer> map = new HashMap<CollidingKey, Integer>(128);
        for (int i = 0; i < 64; i++) {
            map.put(new CollidingKey(i), Integer.valueOf(i * 10));
        }
        int sum = 0;
        for (int i = 0; i < 64; i++) {
            sum += map.get(new CollidingKey(i)).intValue();
        }
        // Remove most entries to force untreeification
        for (int i = 0; i < 58; i++) {
            map.remove(new CollidingKey(i));
        }
        int remSum = 0;
        for (int i = 58; i < 64; i++) {
            remSum += map.get(new CollidingKey(i)).intValue();
        }
        System.out.println("SUM:" + sum + "|REM_SIZE:" + map.size() + "|REM_SUM:" + remSum);
    }
}
