import java.util.Date;
import java.util.Observable;

public class DeprUser extends Observable {
    @SuppressWarnings({"deprecation", "removal"})
    public int sample() {
        Date d = new Date(120, 0, 1);
        Integer boxed = new Integer(d.getYear());
        return boxed.intValue();
    }
}
