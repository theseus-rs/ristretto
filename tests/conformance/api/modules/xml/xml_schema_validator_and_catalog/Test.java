import java.io.StringReader;
import java.net.URI;
import javax.xml.XMLConstants;
import javax.xml.catalog.Catalog;
import javax.xml.catalog.CatalogFeatures;
import javax.xml.catalog.CatalogManager;
import javax.xml.transform.stream.StreamSource;
import javax.xml.validation.Schema;
import javax.xml.validation.SchemaFactory;
import javax.xml.validation.Validator;
import org.xml.sax.SAXException;

public class Test {
    public static void main(String[] args) throws Exception {
        String xsd = "<xs:schema xmlns:xs='http://www.w3.org/2001/XMLSchema'>"
                + "<xs:element name='order'>"
                + "<xs:complexType><xs:sequence>"
                + "<xs:element name='id' type='xs:integer'/>"
                + "<xs:element name='item' type='xs:string'/>"
                + "</xs:sequence></xs:complexType>"
                + "</xs:element></xs:schema>";

        SchemaFactory sf = SchemaFactory.newInstance(XMLConstants.W3C_XML_SCHEMA_NS_URI);
        Schema schema = sf.newSchema(new StreamSource(new StringReader(xsd)));
        Validator validator = schema.newValidator();

        validator.validate(new StreamSource(new StringReader("<order><id>42</id><item>book</item></order>")));
        System.out.println("VALID_XML:OK");

        try {
            validator.validate(new StreamSource(new StringReader("<order><id>not-int</id><item>book</item></order>")));
            System.out.println("INVALID_XML:UNEXPECTED_OK");
        } catch (SAXException e) {
            System.out.println("INVALID_XML:SAXException");
        }

        // XML Catalog API resolution
        java.nio.file.Path catFile = java.nio.file.Files.createTempFile("conformance-cat-", ".xml");
        try {
            String catXml = "<?xml version='1.0'?>"
                    + "<catalog xmlns='urn:oasis:names:tc:entity:xmlns:xml:catalog'>"
                    + "<uri name='http://example.test/schema.xsd' uri='local/schema.xsd'/>"
                    + "</catalog>";
            java.nio.file.Files.writeString(catFile, catXml);
            Catalog catalog = CatalogManager.catalog(CatalogFeatures.defaults(), catFile.toUri());
            String resolved = catalog.matchURI("http://example.test/schema.xsd");
            System.out.println("CATALOG_MATCH:" + (resolved != null && resolved.endsWith("/local/schema.xsd")));
        } finally {
            java.nio.file.Files.deleteIfExists(catFile);
        }
    }
}
