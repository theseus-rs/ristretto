import java.util.ArrayList;
import java.util.List;
import java.util.logging.Logger;

public class ApiSurface {
    public List<String> publicMethod() {
        Logger log = Logger.getLogger("private.impl");
        List<String> list = new ArrayList<>();
        list.add(log.getName());
        return list;
    }
}
