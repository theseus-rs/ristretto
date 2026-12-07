import java.security.Permission;
import java.util.PropertyPermission;

@SuppressWarnings("removal")
public class CustomStartupSM extends SecurityManager {
    @Override
    public void checkPermission(Permission perm) {
        if (perm instanceof PropertyPermission
                && "custom.startup.blocked".equals(perm.getName())) {
            throw new SecurityException("blocked-by-custom-startup-sm");
        }
    }
}
