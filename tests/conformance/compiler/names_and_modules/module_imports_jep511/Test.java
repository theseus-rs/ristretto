import module java.base;
import java.util.Date;

public class Test {
    public static void main(String[] args) {
        List<String> items = List.of("a", "b", "c");
        Map<String, Integer> map = new LinkedHashMap<>();
        for (String item : items) {
            map.put(item, item.length());
        }
        Date d = new Date(0L);
        System.out.println("map=" + map + " epoch=" + d.getTime());
    }
}
