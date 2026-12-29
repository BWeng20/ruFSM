//! Tests the files that are written by the serializer.
#![cfg(all(feature = "xml", feature = "serializer"))]

use std::fs;
use std::path::Path;

use rufsm::fsm::Fsm;
use rufsm::scxml_reader;
use rufsm::serializer::default_protocol_reader::DefaultProtocolReader;
use rufsm::serializer::default_protocol_writer::DefaultProtocolWriter;
use rufsm::serializer::fsm_reader::FsmReader;
use rufsm::serializer::fsm_writer::FsmWriter;

fn write(fsm: &Fsm) -> Vec<u8> {
    let mut writer: FsmWriter<Vec<u8>> =
        FsmWriter::new(Box::new(DefaultProtocolWriter::new(Vec::new())));
    writer.write(fsm);
    writer.close();
    writer.get_writer().clone()
}

/// The folder "binary" is the same in javaFSM ("src/test/resources/binary"), so both projects create identical files.\
/// Changed documents have to be converted again and copied to the other project.
#[test]
fn files_are_identical_to_java_fsm() {
    let mut count = 0;
    let temp = std::env::temp_dir().join(format!("rfsm_binary_{}", std::process::id()));
    fs::create_dir_all(&temp).unwrap();
    for entry in fs::read_dir("tests/data/binary").unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "scxml") {
            continue;
        }
        count += 1;
        let expected = fs::read(path.with_extension("rfsm")).unwrap();
        let xml = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        let file = temp.join(path.file_name().unwrap());
        for content in [xml.clone(), xml.replace('\n', "\r\n")] {
            fs::write(&file, content).unwrap();
            let fsm = scxml_reader::parse_from_xml_file(Path::new(&file), &[]).unwrap();
            assert!(write(&fsm) == expected, "{}", path.display());
        }
        // The ids don't change if a binary file is written again.
        let fsm = FsmReader::new(Box::new(DefaultProtocolReader::new(&expected[..])))
            .read()
            .unwrap();
        assert!(write(&fsm) == expected, "{}", path.display());
    }
    fs::remove_dir_all(&temp).unwrap();
    assert_eq!(count, 3);
}
