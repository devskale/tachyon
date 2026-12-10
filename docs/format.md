# The shard file

A shard is one read-only file for one country (`at.idx`, `de.idx`), or `world.idx` for the places known
everywhere. The server maps it into memory and reads it in place. Nothing is parsed when it opens, so opening
takes milliseconds, and the operating system keeps in memory only the pages searches touch.

## Layout

```text
+-------------------------------------------------------------------+
| Header: magic "TACHYON\x03" (8 B) | n_sections (u64) | directory  |
|   Each directory entry: section id (u64), offset (u64), len (u64) |
+-------------------------------------------------------------------+
| Hot routing sections (kept in RAM):                               |
|   Meta (JSON), Coverage (8 KB bitmap), WordBloom (~1.25 B/word)   |
+-------------------------------------------------------------------+
| Dictionary & typo-scan sections:                                  |
|   Words (front-coded), Word masks (8 B), Word pairs (8 B),        |
|   Word lengths (1 B), Sounds (DE phonetic), Prefix entries        |
+-------------------------------------------------------------------+
| Inverted index & spatial grid:                                    |
|   Postings + offsets (rank-ordered), Places + Place words +       |
|   Place members, Classes, Grid (0.01 deg cells)                   |
+-------------------------------------------------------------------+
| Payload sections (read only for surviving candidates):            |
|   Entries + Entry blocks, House numbers, Street lines (reverse),  |
|   Translated names, Strings (front-coded)                         |
+-------------------------------------------------------------------+
```

All numbers are little-endian. Every section starts on an 8-byte boundary. `Shard::open` validates section bounds, metadata lengths, and every offset table before a shard is accepted for serving.

## How one query walks a shard

1. **Shard routing (`World::guess`):** Each country shard checks its compact `WordBloom` (and `Coverage` bitmap when a map view is given) in RAM so irrelevant countries never page their dictionaries from disk.
2. **Word expansion (`Words`, `Word masks`, `Word pairs`, `Word lengths`):** Exact and prefix lookups binary-search the front-coded `Words` blocks. When typos are needed, SIMD (AVX2 + POPCNT) filters candidate dictionary words by length, 64-bit letter mask and 64-bit letter-pair mask before any edit distance runs.
3. **Candidate gathering (`Postings`, `Place members`, `Grid`):** Search starts from the rarest query word (and nearby grid cells when a map view is given). Because every list is stored in entry-rank order, capped walks naturally see the highest-importance candidates first.
4. **Scoring (`Entries`, `Places`, `House numbers`):** Each candidate entry is decoded by varint word IDs without touching display strings. Town/district/state tokens are checked via its shared `Places` tuple, and house numbers are scanned linearly in a few bytes per street.
5. **Formatting (`Strings`, `Translated names`):** Only the top `limit` winners decode their display strings and optional language-specific names into GeoJSON.

## Encodings used throughout

- **Varint**: 7 bits a byte, low bits first, the high bit says another byte follows. Signed values are zigzag-coded
  first.
- **Front-coded strings**: sorted strings in blocks of 16. The first of a block is written in full, every other
  one as the number of bytes it shares with the string before it and the bytes that follow. A table has the offset
  of every block. Finding a string is a binary search over the blocks' first strings and a walk through one block.
- **Coordinates**: units of 0.00001 degrees (about a metre), counted from the shard's south-west corner.

## Sections

| Section | What it holds | How |
| --- | --- | --- |
| Meta | country, languages, sources, dates, counts, bounding box, origin, country names | JSON |
| Strings | every name, place name, postcode and tag value once, sorted | front-coded |
| Words | the dictionary: every word of every name, sorted, so the words a prefix begins are one range | front-coded |
| Word masks | per word, which letters it has, one bit each | 8 bytes a word |
| Word pairs | per word, which pairs of neighbouring letters it has, hashed onto 64 bits | 8 bytes a word |
| Word lengths | per word, its length in characters | 1 byte a word |
| Postings | per word, the entries that carry it in a name, in what their kind is called or in their street, in rank order | count, then the gaps between entry numbers as varints |
| Posting offsets | where each word's list begins | 4 bytes a word |
| Entries | one record per place, street or named object, in rank order | varints, see below |
| Entry blocks | the offset of every 8th entry | 8 bytes a block |
| Places | the (town, district, county, state, country, locality) tuples entries lie in, each once, with the words of the town, district and locality (near) and of the county, state and country (far) | varints |
| Place words | which place tuples a word names | sorted pairs of 4 + 4 bytes |
| Place members | per place tuple, the entries that lie in it, in rank order | offsets, gaps as varints |
| Classes | the (key, value) pairs entries have, each once, with the words people call that kind of object | varints |
| House numbers | per street, its numbers in order with their points | see below |
| Grid | per cell of 0.01 degrees, its entries in rank order | sorted cell keys, offsets, gaps as varints |
| Sounds | German shards: words by the hash of their phonetic code | sorted pairs of 4 + 4 bytes |
| Prefix entries | for beginnings shared by more than 1,500 words, their 64 most important entries | 16-byte keys, 64 entry numbers each |
| Coverage | which one-degree cells of the world the shard has anything in | a bitmap of 8,100 bytes |
| Street lines | simplified polylines of streets for reverse geocoding, indexed by `(ent_id << 32 | off)` | sorted 8-byte offsets + delta varints |
| Translated names | `name:de`, `name:fr`, `name:it` when different from `name` | sorted 8-byte `(ent_id, lang, str_id)` |
| Adm lang names | translated `city`/`district`/`county`/`state`/`locality` (`en`, `de`, `fr`, `it`) | sorted 8-byte `(adm_id, field, lang, str_id)` |
| Word bloom | compact 2-hash Bloom filter of dictionary words and 3-char prefixes (~1.25 bytes/word) for positionless routing | bit array |

### An entry

Entries are numbered by rank: importance first, places before streets before objects. Because every posting list
and every grid cell is in entry order, the first entries of any list are its most important ones, and a search
that cannot look at everything looks at the best first.

| Field | Size |
| --- | --- |
| length of the record | varint |
| flags: kind (place, street, object), has extent, has house numbers, has an OpenStreetMap id, has an English name, has an address of its own, joined name | 1 byte |
| class, name, place tuple, postcode | 4 varints |
| x, y | 2 varints |
| importance | 1 byte |
| address type and place size | 1 byte |
| OpenStreetMap type and id | 1 byte + varint, optional |
| extent: distances from the point to the west, north, east and south edge | 4 varints, optional |
| English name | varint, optional |
| street and house number of a named object | 2 varints, optional |
| counts: display words, name words, extra words, street words | 4 bytes |
| word numbers: names, then extras (joined and split forms, transliterations), then the street's words | varints |
| house numbers: offset and count | 2 varints, optional |

An entry does not store the words of its town, county or state. Those belong to its place tuple, which thousands
of entries share. In the other direction every tuple lists its entries, so "Hauptstraße" in "Hanau" starts from
the few thousand entries of Hanau and never looks at the other Hauptstraßen of the country.

### House numbers

A street's numbers are sorted by their leading number. Each is written as the gap to the number before it, an
optional rest (`a`, `-16`, `/3`), and the distance of its point to the point before it. Most take 3 to 4 bytes.

## Why not a search engine library

A geocoder's index is written once and read a million times, its documents are short, and its queries are mostly
prefixes typed one key at a time. A general inverted index pays for updates, segments, scoring models and long
documents that are never needed here. The format above is small because it only does what a geocoder asks of it.
