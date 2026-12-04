# batch-exif
### Batch Exif Fully Offline Editor in Rust/Iced
- Works with `.jpg`, `.png`, and `.tiff` images
- Adds EXIF and XMP data fields largely targeting genealogical records
- Capable of inputting multiple metadata fields on multiple images with one button

### Quick Notes
- There are basically 3 standards for photo metadata
    - EXIF: oldest standard, near universal compatibility, largely focused on camera settings
    - IPTC: pretty much phased out, combined into XMP
    - XMP: Adobe developed standard, can contain EXIF but usually kept separate for compatibility
- This program helps edit `.jpg`, `.png`, and `.tiff` images to add EXIF and XMP data fields largely targeting genealogy
- If multiple images are selected, only common metadata will be shown
- If new metadata is input, it will be applied to all selected images
- Any non-common fields between the images will remain the same (shown as "differs")
- Erasing a field removes it from the images; the ✕ button also clears a field whose values differ
- Only the fields you change are written; other EXIF and XMP data (ratings, keywords, etc.) is preserved
- People are separated with semicolons, so names can contain commas (`Smith, John; Doe, Jane`)
- Inputs are validated before anything is saved, and files are saved atomically

### Demo
![3.5](v3.5.png)

### Genealogical EXIF & XMP Metadata Reference

| Variable / Tag | Standard | Description |
| :--- | :--- | :--- |
| **DateTimeOriginal** | EXIF | Combined date and time when the original photograph was taken. |
| **DigitizedDate / CreateDate** | EXIF | Date and time when the physical photo print or negative was digitally scanned. |
| **OffsetTimeOriginal** | EXIF | The UTC timezone offset corresponding to the original timestamp. |
| **GPSLatitude / GPSLatitudeRef** | EXIF | Numerical latitude coordinate and hemisphere reference (`N` / `S`). |
| **GPSLongitude / GPSLongitudeRef** | EXIF | Numerical longitude coordinate and hemisphere reference (`E` / `W`). |
| **GPSAltitude / GPSAltitudeRef** | EXIF | Elevation above sea level and reference base. |
| **ImageDescription** | EXIF | Caption or contextual description of the photograph. |
| **Artist** | EXIF | Photographer or credit name. |
| **photoshop:City** | XMP | City associated with the photo location. |
| **photoshop:State** | XMP | State or province where the photo was taken. |
| **photoshop:Country** | XMP | Country where the photo was taken. |
| **Iptc4xmpCore:Location** | XMP | Specific sub-location, venue, or landmark. |
| **dc:subject** | XMP | Tagged list of people appearing in the photo, stored as an RDF bag (`<rdf:Bag>`). |

### Tests
```bash
cargo test
```

### Arch Windows Cross Compilation
```bash
sudo pacman -S mingw-w64-gcc
rustup target add x86_64-pc-windows-gnu
```
```bash
cargo build --release --target x86_64-pc-windows-gnu
ls target/x86_64-pc-windows-gnu/release/batch-exif.exe
```
