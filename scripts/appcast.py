"""Adds a release to a Sparkle appcast (newest first), creating the file if needed.

  python3 -I scripts/appcast.py <appcast.xml> <version> <zip url> <zip length> <edSignature> <notes>

<notes> is a release-notes file (.md, .txt or .html, put inline) or an https:// link to them.
Used by scripts/release-mac.sh and the Mac job in .github/workflows/release.yml.
"""
import email.utils
import os
import sys
import xml.etree.ElementTree as ET

SP = "http://www.andymatuschak.org/xml-namespaces/sparkle"


def main(appcast, version, url, length, signature, notes):
    if not url.startswith("https://"):
        sys.exit("the zip's URL must be https://")
    if not length.isdigit() or not signature:
        sys.exit("length and signature come from sign_update")
    ET.register_namespace("sparkle", SP)
    ET.register_namespace("dc", "http://purl.org/dc/elements/1.1/")
    if os.path.exists(appcast):
        rss = ET.parse(appcast).getroot()
    else:
        rss = ET.Element("rss", {"version": "2.0"})
        ET.SubElement(ET.SubElement(rss, "channel"), "title").text = "Ferry"
    channel = rss.find("channel")
    item = ET.Element("item")
    ET.SubElement(item, "title").text = f"Ferry {version}"
    ET.SubElement(item, "pubDate").text = email.utils.formatdate(usegmt=True)
    ET.SubElement(item, f"{{{SP}}}version").text = version
    ET.SubElement(item, f"{{{SP}}}shortVersionString").text = version
    ET.SubElement(item, f"{{{SP}}}minimumSystemVersion").text = "15.0"
    if notes.startswith("https://"):
        ET.SubElement(item, f"{{{SP}}}releaseNotesLink").text = notes
    else:
        fmt = {".md": "markdown", ".txt": "plain-text"}.get(os.path.splitext(notes)[1].lower(), "html")
        description = ET.SubElement(item, "description", {f"{{{SP}}}format": fmt})
        with open(notes, encoding="utf-8") as f:
            description.text = f.read().strip()
    ET.SubElement(item, "enclosure", {
        "url": url, "length": length, "type": "application/octet-stream", f"{{{SP}}}edSignature": signature,
    })
    first = next((i for i, child in enumerate(channel) if child.tag == "item"), len(channel))
    channel.insert(first, item)
    ET.indent(rss)
    ET.ElementTree(rss).write(appcast, encoding="utf-8", xml_declaration=True)


if __name__ == "__main__":
    if len(sys.argv) != 7:
        sys.exit(__doc__)
    main(*sys.argv[1:])
