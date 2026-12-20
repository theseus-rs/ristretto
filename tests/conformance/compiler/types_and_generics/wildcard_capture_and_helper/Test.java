import java.util.*;

public class Test {
    static void swapFirstTwo(List<?> list) {
        swapHelper(list);
    }

    private static <T> void swapHelper(List<T> list) {
        T tmp = list.get(0);
        list.set(0, list.get(1));
        list.set(1, tmp);
    }

    static <T> T firstOrNull(List<? extends T> list) {
        return list.isEmpty() ? null : list.get(0);
    }

    static void addInts(List<? super Integer> sink) {
        sink.add(Integer.valueOf(7));
        sink.add(Integer.valueOf(9));
    }

    public static void main(String[] args) {
        List<String> words = new ArrayList<String>(Arrays.asList("alpha", "beta"));
        swapFirstTwo(words);
        List<Number> nums = new ArrayList<Number>();
        addInts(nums);
        System.out.println("swapped=" + words);
        System.out.println("first=" + firstOrNull(words));
        System.out.println("nums=" + nums);
    }
}
