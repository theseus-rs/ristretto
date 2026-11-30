package foreign;

public class Visible {
    public static int anchor() { return PackageHidden.secret; }
}

class PackageHidden {
    static int secret = 7;
}
