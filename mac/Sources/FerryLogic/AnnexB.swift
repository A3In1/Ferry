import Foundation

/// P10: H.264 Annex-B access units (start codes) as the NAL units inside, and as AVCC
/// (4-byte big-endian lengths), which VideoToolbox and AVSampleBufferDisplayLayer take.
public enum AnnexB {
    /// The NAL units in `data`, start codes removed.
    public static func units(_ data: Data) -> [Data] {
        let b = [UInt8](data)
        var starts: [(at: Int, code: Int)] = []
        var i = 0
        while i + 2 < b.count {
            if b[i] == 0, b[i + 1] == 0 {
                if b[i + 2] == 1 { starts.append((i, 3)); i += 3; continue }
                if i + 3 < b.count, b[i + 2] == 0, b[i + 3] == 1 { starts.append((i, 4)); i += 4; continue }
            }
            i += 1
        }
        return starts.enumerated().compactMap { n, s in
            let from = s.at + s.code, to = n + 1 < starts.count ? starts[n + 1].at : b.count
            return to > from ? Data(b[from..<to]) : nil
        }
    }

    /// NAL unit type (5 IDR, 7 SPS, 8 PPS).
    public static func type(_ unit: Data) -> UInt8 { (unit.first ?? 0) & 0x1F }

    /// The units as AVCC, leaving out parameter sets (they go in the format description).
    public static func avcc(_ data: Data) -> Data {
        var out = Data()
        for u in units(data) where ![7, 8].contains(type(u)) {
            var len = UInt32(u.count).bigEndian
            out.append(Data(bytes: &len, count: 4))
            out.append(u)
        }
        return out
    }
}
