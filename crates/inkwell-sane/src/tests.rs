use std::io::Read;
use std::net::TcpStream;

use inkwell_device::FakeScanner;

use super::*;
use options::Id;

fn caps() -> inkwell_ledm::ScanCaps {
    let raw = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/deskjet2050/scan-caps.http")).unwrap();
    let r = inkwell_ledm::http::ResponseParser::new().feed(&raw).unwrap().unwrap();
    inkwell_ledm::ScanCaps::parse(&r.text()).unwrap()
}

fn server(dev: FakeScanner, allow: Vec<Net>) -> (Arc<FakeScanner>, SocketAddr) {
    let dev = Arc::new(dev);
    let scanner = Arc::new(Scanner::new(dev.clone(), caps()));
    let info = DeviceInfo { name: "inkwell".into(), vendor: "HP".into(), model: "Deskjet 2050 J510".into(), kind: "flatbed scanner".into() };
    let srv = Arc::new(Server::new(scanner, info, Config { allow, data_ports: None }));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || srv.serve(l));
    (dev, addr)
}

/// A minimal `net` backend.
struct Client {
    w: TcpStream,
    r: Reader<BufReader<TcpStream>>,
}

impl Client {
    fn connect(addr: SocketAddr) -> (Self, i32) {
        let s = TcpStream::connect(addr).unwrap();
        let mut c = Self { w: s.try_clone().unwrap(), r: Reader::new(BufReader::new(s)) };
        c.send(Writer::new().word(proc::INIT).word(VERSION_CODE).string(Some("tester")));
        let st = c.r.word().unwrap();
        let _version = c.r.word().unwrap();
        (c, st)
    }
    fn send(&mut self, w: &mut Writer) {
        w.send(&mut self.w).unwrap();
    }
    fn set_word(&mut self, opt: i32, v: i32) -> (i32, i32, i32) {
        self.send(Writer::new().word(proc::CONTROL_OPTION).word(0).word(opt).word(1).word(options::TYPE_INT).word(4).word(1).word(v));
        self.option_reply()
    }
    fn set_str(&mut self, opt: i32, v: &str) -> (i32, i32, i32) {
        let mut w = Writer::new();
        w.word(proc::CONTROL_OPTION).word(0).word(opt).word(1).word(options::TYPE_STRING).word(16).padded(v, 16);
        self.send(&mut w);
        self.option_reply()
    }
    /// status, info, first word of the value (or the string length).
    fn option_reply(&mut self) -> (i32, i32, i32) {
        let st = self.r.word().unwrap();
        let info = self.r.word().unwrap();
        let ty = self.r.word().unwrap();
        let _size = self.r.word().unwrap();
        let v = if ty == options::TYPE_STRING { self.r.bytes().unwrap().len() as i32 } else { self.r.words().unwrap().first().copied().unwrap_or(0) };
        let _res = self.r.string().unwrap();
        (st, info, v)
    }
    fn params(&mut self) -> [i32; 7] {
        self.send(Writer::new().word(proc::GET_PARAMETERS).word(0));
        std::array::from_fn(|_| self.r.word().unwrap())
    }
    fn start(&mut self) -> (i32, u16) {
        self.send(Writer::new().word(proc::START).word(0));
        let st = self.r.word().unwrap();
        let port = self.r.word().unwrap() as u16;
        assert_eq!(self.r.word().unwrap(), 0x1234);
        self.r.string().unwrap();
        (st, port)
    }
}

/// Reads the data records; returns the bytes and the final status.
fn read_data(s: &mut TcpStream) -> (Vec<u8>, i32, usize) {
    let mut data = Vec::new();
    let mut records = 0;
    loop {
        let mut len = [0u8; 4];
        s.read_exact(&mut len).unwrap();
        let n = u32::from_be_bytes(len);
        if n == 0xffff_ffff {
            let mut st = [0u8; 1];
            s.read_exact(&mut st).unwrap();
            return (data, i32::from(st[0]), records);
        }
        let mut b = vec![0u8; n as usize];
        s.read_exact(&mut b).unwrap();
        data.extend_from_slice(&b);
        records += 1;
    }
}

#[test]
fn a_scan_streams_to_the_client_in_records() {
    let (dev, addr) = server(FakeScanner { piece: 300, ..FakeScanner::new(64, 48, 1) }, Net::local());
    let (mut c, st) = Client::connect(addr);
    assert_eq!(st, status::GOOD);
    c.send(Writer::new().word(proc::GET_DEVICES));
    assert_eq!((c.r.word().unwrap(), c.r.word().unwrap(), c.r.word().unwrap()), (status::GOOD, 2, 0));
    let names: Vec<_> = (0..4).map(|_| c.r.string().unwrap().unwrap()).collect();
    assert_eq!(names, ["inkwell", "HP", "Deskjet 2050 J510", "flatbed scanner"]);
    assert_eq!(c.r.word().unwrap(), 1);
    c.send(Writer::new().word(proc::OPEN).string(Some("inkwell")));
    assert_eq!((c.r.word().unwrap(), c.r.word().unwrap(), c.r.string().unwrap()), (status::GOOD, 0, None));
    c.send(Writer::new().word(proc::GET_OPTION_DESCRIPTORS).word(0));
    let n = c.r.word().unwrap();
    assert_eq!(n as usize, options::ALL.len());
    // Skip through the descriptors (checks the encoding is well-formed).
    for _ in 0..n {
        assert_eq!(c.r.word().unwrap(), 0);
        for _ in 0..3 {
            c.r.string().unwrap();
        }
        for _ in 0..4 {
            c.r.word().unwrap();
        }
        match c.r.word().unwrap() {
            0 => {}
            1 => {
                assert_eq!(c.r.word().unwrap(), 0);
                (0..3).for_each(|_| {
                    c.r.word().unwrap();
                });
            }
            2 => {
                c.r.words().unwrap();
            }
            3 => (0..c.r.word().unwrap()).for_each(|_| {
                c.r.string().unwrap();
            }),
            other => panic!("constraint {other}"),
        }
    }
    let idx = |id: Id| options::ALL.iter().position(|&x| x == id).unwrap() as i32;
    assert_eq!(c.set_str(idx(Id::Mode), "Gray"), (status::GOOD, options::INFO_RELOAD_PARAMS, 6));
    assert_eq!(c.set_word(idx(Id::Resolution), 75).0, status::GOOD);
    assert_eq!(c.set_word(idx(Id::CleanUp), 0), (status::GOOD, 0, 0));
    assert_eq!(c.params(), [status::GOOD, 0, 1, 637, 637, 877, 8]);
    let (st, port) = c.start();
    assert_eq!(st, status::GOOD);
    // START promised the requested frame; the fake device's 64 × 48 page is fitted into it.
    assert_eq!(c.params(), [status::GOOD, 0, 1, 637, 637, 877, 8]);
    let mut d = TcpStream::connect((addr.ip(), port)).unwrap();
    let (data, st, records) = read_data(&mut d);
    assert_eq!((st, data.len()), (status::EOF, 637 * 877));
    assert!(records > 1, "lines go out as they arrive");
    assert_eq!(data[10 * 637 + 5], dev.pixel(5, 10, 0));
    assert_eq!(data[10 * 637 + 100], 255, "narrow device lines are padded with white");
    assert_eq!(data[100 * 637 + 5], 255, "a short device page is padded with white");
    assert!(dev.posted.lock().unwrap()[0].contains("<Format>Raw</Format>"));
    c.send(Writer::new().word(proc::CANCEL).word(0));
    assert_eq!(c.r.word().unwrap(), 0);
    c.send(Writer::new().word(proc::EXIT));
}

#[test]
fn cancel_during_the_scan_ends_it_with_cancelled() {
    let (_dev, addr) = server(FakeScanner { piece: 192, delay: Duration::from_millis(5), ..FakeScanner::new(64, 400, 3) }, Net::local());
    let (mut c, _) = Client::connect(addr);
    c.send(Writer::new().word(proc::OPEN).string(Some("")));
    let _ = (c.r.word().unwrap(), c.r.word().unwrap(), c.r.string().unwrap());
    let (st, port) = c.start();
    assert_eq!(st, status::GOOD);
    let mut d = TcpStream::connect((addr.ip(), port)).unwrap();
    let mut first = [0u8; 4];
    let t = Instant::now();
    d.read_exact(&mut first).unwrap();
    assert!(t.elapsed() < Duration::from_millis(1800), "lines arrive while the page scans");
    c.send(Writer::new().word(proc::CANCEL).word(0));
    assert_eq!(c.r.word().unwrap(), 0);
    let mut rest = Vec::new();
    d.read_to_end(&mut rest).unwrap();
    assert_eq!(&rest[rest.len() - 5..], &[0xff, 0xff, 0xff, 0xff, status::CANCELLED as u8]);
    // A second START while the first is still winding down, or after, is answered (busy or good).
    let (st, _) = c.start();
    assert!(st == status::GOOD || st == status::DEVICE_BUSY, "{st}");
}

#[test]
fn clients_outside_the_allowed_networks_are_refused() {
    let (_dev, addr) = server(FakeScanner::new(8, 8, 1), vec![Net::parse("10.0.0.0/8").unwrap()]);
    let (_c, st) = Client::connect(addr);
    assert_eq!(st, status::ACCESS_DENIED);
}

#[test]
fn networks() {
    let n = Net::parse("192.168.7.0/24").unwrap();
    assert!(n.contains("192.168.7.9".parse().unwrap()) && !n.contains("192.168.8.1".parse().unwrap()));
    assert!(n.contains("::ffff:192.168.7.9".parse().unwrap()));
    assert!(Net::parse("fe80::/10").unwrap().contains("fe80::1".parse().unwrap()));
    assert_eq!(Net::parse("10.0.0.0/33"), None);
}
