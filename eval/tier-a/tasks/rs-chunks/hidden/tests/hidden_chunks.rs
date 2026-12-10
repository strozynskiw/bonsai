use chunked::Chunks;

#[test]
fn even_split_full_chunks() {
    let data = [1, 2, 3, 4];
    let parts: Vec<&[i32]> = Chunks::new(&data, 2).collect();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0], &[1, 2]);
    assert_eq!(parts[1], &[3, 4]);
}

#[test]
fn partial_tail_is_returned() {
    let data = [1, 2, 3, 4, 5];
    let parts: Vec<&[i32]> = Chunks::new(&data, 2).collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[2], &[5]);
}

#[test]
fn empty_input_yields_nothing() {
    let data: [i32; 0] = [];
    assert_eq!(Chunks::new(&data, 3).count(), 0);
}

#[test]
fn chunk_larger_than_data() {
    let data = [1, 2, 3];
    let parts: Vec<&[i32]> = Chunks::new(&data, 10).collect();
    assert_eq!(parts, vec![&[1, 2, 3][..]]);
}

#[test]
fn size_one() {
    let data = [7, 8, 9];
    let parts: Vec<&[i32]> = Chunks::new(&data, 1).collect();
    assert_eq!(parts, vec![&[7][..], &[8][..], &[9][..]]);
}
