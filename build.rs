//! Gives the exe its icon. That normally takes a resource compiler; the format is
//! simple enough to write directly as an object file for the linker.

#[path = "src/icon.rs"]
mod icon;

const SIZES: [usize; 8] = [16, 20, 24, 32, 40, 48, 64, 256];
const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const ENGLISH_US: u32 = 0x409;
/// In a directory entry: the offset leads to another directory, not to data.
const SUBDIRECTORY: u32 = 0x8000_0000;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon.rs");
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("icon.o");
    std::fs::write(&path, object(&resources())).unwrap();
    println!("cargo:rustc-link-arg-bins={}", path.display());
}

/// Type, number and content of every resource, in the order Windows requires.
fn resources() -> Vec<(u32, u32, Vec<u8>)> {
    let mut list = Vec::new();
    let mut group = Vec::new();
    group.extend(words(&[0, 1, SIZES.len() as u16]));
    for (i, size) in SIZES.into_iter().enumerate() {
        let id = i as u32 + 1;
        let image = image(size);
        group.extend([size as u8, size as u8, 0, 0]); // 256 is written as 0
        group.extend(words(&[1, 32]));
        group.extend((image.len() as u32).to_le_bytes());
        group.extend(words(&[id as u16]));
        list.push((RT_ICON, id, image));
    }
    list.push((RT_GROUP_ICON, 1, group));
    list
}

/// One size of the icon as a bitmap: bottom row first, then an unused mask.
fn image(size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for value in [40, size as u32, 2 * size as u32, 0x0020_0001, 0, 0, 0, 0, 0, 0] {
        out.extend(value.to_le_bytes());
    }
    for row in icon::draw(size, icon::BLACK).chunks(size * 4).rev() {
        out.extend(row);
    }
    out.resize(out.len() + size.div_ceil(32) * 4 * size, 0);
    out
}

/// A COFF object holding a `.rsrc` section: directories by type, number and
/// language, then a description of each resource, then their contents.
fn object(resources: &[(u32, u32, Vec<u8>)]) -> Vec<u8> {
    let types = [RT_ICON, RT_GROUP_ICON];
    let count = resources.len() as u32;
    let directory = |entries: u32| 16 + 8 * entries;
    let of_type = |kind: u32| resources.iter().filter(|r| r.0 == kind).count() as u32;

    let languages = directory(2) + types.iter().map(|t| directory(of_type(*t))).sum::<u32>();
    let descriptions = languages + count * directory(1);
    let contents = descriptions + count * 16;

    let mut tree = Vec::new();
    let header = |tree: &mut Vec<u8>, entries: u32| {
        tree.extend([0; 12]);
        tree.extend(words(&[0, entries as u16]));
    };
    header(&mut tree, 2);
    let mut at = directory(2);
    for kind in types {
        tree.extend(longs(&[kind, at | SUBDIRECTORY]));
        at += directory(of_type(kind));
    }
    let mut index = 0;
    for kind in types {
        header(&mut tree, of_type(kind));
        for resource in resources.iter().filter(|r| r.0 == kind) {
            tree.extend(longs(&[resource.1, (languages + index * directory(1)) | SUBDIRECTORY]));
            index += 1;
        }
    }
    for i in 0..count {
        header(&mut tree, 1);
        tree.extend(longs(&[ENGLISH_US, descriptions + i * 16]));
    }
    let mut data = Vec::new();
    let mut relocations = Vec::new();
    for (_, _, content) in resources {
        // The linker turns this offset into an address; tell it where.
        relocations.extend(longs(&[tree.len() as u32, 0]));
        relocations.extend(words(&[3])); // IMAGE_REL_AMD64_ADDR32NB
        tree.extend(longs(&[contents + data.len() as u32, content.len() as u32, 0, 0]));
        data.extend(content);
        data.resize(data.len().next_multiple_of(8), 0);
    }
    tree.extend(data);

    const HEADERS: u32 = 20 + 40;
    let after_section = HEADERS + tree.len() as u32;
    let symbols = after_section + relocations.len() as u32;
    let mut out = Vec::new();
    out.extend(words(&[0x8664, 1])); // x64, one section
    out.extend(longs(&[0, symbols, 1]));
    out.extend(words(&[0, 0]));
    out.extend(b".rsrc\0\0\0");
    out.extend(longs(&[0, 0, tree.len() as u32, HEADERS, after_section, 0]));
    out.extend(words(&[count as u16, 0]));
    out.extend(longs(&[0x4030_0040])); // initialised data, read-only, aligned to 4
    out.extend(tree);
    out.extend(relocations);
    // The one symbol: the start of the section, which the offsets count from.
    out.extend(b".rsrc\0\0\0");
    out.extend(longs(&[0]));
    out.extend(words(&[1, 0]));
    out.extend([3, 0]);
    out.extend(longs(&[4])); // empty string table
    out
}

fn words(values: &[u16]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn longs(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
