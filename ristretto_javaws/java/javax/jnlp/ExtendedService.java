package javax.jnlp;

import java.io.File;
import java.io.IOException;

public interface ExtendedService {
    FileContents openFile(File file) throws IOException;

    FileContents[] openFiles(File[] files) throws IOException;
}
