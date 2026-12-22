import java.util.List;

public class InvarianceError {
    void bad(List<String> strings) {
        List<Object> objects = strings;
        System.out.println(objects);
    }
}
