import java.io.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import javax.xml.parsers.*;
import javax.xml.stream.*;
import org.xml.sax.*;
import org.xml.sax.helpers.DefaultHandler;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        // StAX write -> XML string
        StringWriter sw = new StringWriter();
        XMLOutputFactory xof = XMLOutputFactory.newInstance();
        XMLStreamWriter writer = xof.createXMLStreamWriter(sw);
        writer.writeStartDocument("UTF-8", "1.0");
        writer.writeStartElement("items");
        writer.writeStartElement("item");
        writer.writeAttribute("k", "1");
        writer.writeCharacters("alpha");
        writer.writeEndElement();
        writer.writeStartElement("item");
        writer.writeAttribute("k", "2");
        writer.writeCharacters("beta");
        writer.writeEndElement();
        writer.writeEndElement();
        writer.writeEndDocument();
        writer.close();
        String xml = sw.toString();

        // StAX read back
        XMLInputFactory xif = XMLInputFactory.newInstance();
        XMLStreamReader reader = xif.createXMLStreamReader(new StringReader(xml));
        List<String> staxItems = new ArrayList<>();
        String currentKey = null;
        while (reader.hasNext()) {
            int ev = reader.next();
            if (ev == XMLStreamConstants.START_ELEMENT && "item".equals(reader.getLocalName())) {
                currentKey = reader.getAttributeValue(null, "k");
            } else if (ev == XMLStreamConstants.CHARACTERS && currentKey != null) {
                staxItems.add(currentKey + "=" + reader.getText());
            } else if (ev == XMLStreamConstants.END_ELEMENT && "item".equals(reader.getLocalName())) {
                currentKey = null;
            }
        }
        reader.close();
        Checks.assertEquals(staxItems, Arrays.asList("1=alpha", "2=beta"), "StAX round-trip");

        // SAX parse verification
        List<String> saxEvents = new ArrayList<>();
        SAXParser parser = SAXParserFactory.newInstance().newSAXParser();
        parser.parse(new ByteArrayInputStream(xml.getBytes(StandardCharsets.UTF_8)), new DefaultHandler() {
            StringBuilder text = new StringBuilder();
            @Override
            public void startElement(String uri, String localName, String qName, Attributes attrs) {
                if ("item".equals(qName)) {
                    text.setLength(0);
                    saxEvents.add("start:" + attrs.getValue("k"));
                }
            }
            @Override
            public void characters(char[] ch, int start, int length) {
                text.append(ch, start, length);
            }
            @Override
            public void endElement(String uri, String localName, String qName) {
                if ("item".equals(qName)) {
                    saxEvents.add("end:" + text.toString());
                }
            }
        });
        Checks.assertEquals(saxEvents, Arrays.asList("start:1", "end:alpha", "start:2", "end:beta"), "SAX events");

        System.out.println("API.MODULES.XML_SAX_STAX passed");
    }
}
