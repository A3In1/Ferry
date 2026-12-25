import SwiftUI

public extension Color {
    /// The one accent; white text on it is readable in light and dark.
    static let ferryBlue = Color(red: 0, green: 113 / 255, blue: 227 / 255)
}

/// The picture on a drawn device's screen: a dusk sky over two hills.
private struct Wallpaper: View {
    var body: some View {
        Canvas { c, s in
            let sky = Gradient(stops: [
                .init(color: Color(red: 0.07, green: 0.23, blue: 0.45), location: 0),
                .init(color: Color(red: 0.18, green: 0.45, blue: 0.72), location: 0.38),
                .init(color: Color(red: 0.56, green: 0.75, blue: 0.88), location: 0.66),
                .init(color: Color(red: 0.96, green: 0.85, blue: 0.75), location: 0.88),
            ])
            c.fill(Path(CGRect(origin: .zero, size: s)), with: .linearGradient(sky, startPoint: .zero, endPoint: CGPoint(x: 0, y: s.height)))
            c.fill(Path(ellipseIn: CGRect(x: s.width * 0.4, y: s.height * 0.83, width: s.width, height: s.height * 0.5)),
                   with: .color(Color(red: 0.06, green: 0.2, blue: 0.37)))
            c.fill(Path(ellipseIn: CGRect(x: -s.width * 0.35, y: s.height * 0.8, width: s.width * 1.1, height: s.height * 0.5)),
                   with: .color(Color(red: 0.03, green: 0.11, blue: 0.22)))
        }
    }
}

/// A drawing of a paired device: a laptop, or a phone for phones and tablets. `width` is the laptop's.
public struct DeviceArt: View {
    let platform: String
    let width: CGFloat

    public init(platform: String, width: CGFloat) {
        self.platform = platform
        self.width = width
    }

    public var body: some View {
        Group {
            if ["android", "ios", "ipados"].contains(platform) { phone } else { laptop }
        }
        .accessibilityHidden(true)
    }

    private var phone: some View {
        let h = width * 0.62
        return Wallpaper()
            .clipShape(.rect(cornerRadius: h * 0.06, style: .continuous))
            .padding(h * 0.02)
            .frame(width: h * 0.48, height: h)
            .background(.black, in: .rect(cornerRadius: h * 0.08, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: h * 0.08, style: .continuous).strokeBorder(.gray, lineWidth: 0.5))
    }

    private var laptop: some View {
        VStack(spacing: 0) {
            Wallpaper()
                .padding([.horizontal, .top], width * 0.016)
                .padding(.bottom, width * 0.03)
                .frame(width: width * 0.82, height: width * 0.53)
                .background(Color(white: 0.045))
                .clipShape(.rect(topLeadingRadius: width * 0.035, topTrailingRadius: width * 0.035))
            LinearGradient(colors: [Color(white: 0.89), Color(white: 0.71), Color(white: 0.53)], startPoint: .top, endPoint: .bottom)
                .overlay(alignment: .top) { Color(white: 0.61).frame(width: width * 0.14, height: width * 0.012) }
                .frame(width: width, height: width * 0.03)
                .clipShape(.rect(bottomLeadingRadius: width * 0.03, bottomTrailingRadius: width * 0.03))
        }
    }
}
