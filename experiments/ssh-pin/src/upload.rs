//! Single fixed test fixture only. No path parsing, shell, or arbitrary OID.
pub const COMMAND: &[u8] = b"git-upload-pack '/fixture.git'";
pub const TIP: &str = "ef74cac02ff743a188a1d752126d2f84698fa30c";
pub fn pkt(body: &[u8]) -> Vec<u8> {
    let mut out = format!("{:04x}", body.len() + 4).into_bytes();
    out.extend(body);
    out
}
pub fn advertise() -> Vec<u8> {
    let mut a = pkt(format!("{TIP} HEAD\0symref=HEAD:refs/heads/main\n").as_bytes());
    a.extend(pkt(format!("{TIP} refs/heads/main\n").as_bytes()));
    a.extend(b"0000");
    a
}
/// One want, no capabilities or pack negotiation. Accept only this exact stream.
pub fn wanted(data: &[u8]) -> bool {
    let mut a = pkt(format!("want {TIP}\n").as_bytes());
    a.extend(b"00000009done\n");
    let mut b = pkt(format!("want {TIP} \n").as_bytes());
    b.extend(b"00000009done\n");
    let mut both = pkt(format!("want {TIP}\n").as_bytes());
    both.extend(&a);
    data == a || data == b || data == both
}
