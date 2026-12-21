import AVFoundation
import FerryCore
import SwiftUI

/// P7.1: pair by scanning the QR code another device shows, or by typing its 8-digit code.
struct PairView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var mode = 0

    var body: some View {
        NavigationStack {
            VStack {
                Picker("How", selection: $mode) {
                    Text("Scan QR code").tag(0)
                    Text("Type a code").tag(1)
                }
                .pickerStyle(.segmented)
                .padding()
                if mode == 0 {
                    QRScanner { ticket in
                        model.pair(ticket: ticket)
                        dismiss()
                    }
                    .clipShape(RoundedRectangle(cornerRadius: 12))
                    .padding()
                    Text("On your other device, choose Show QR code.").foregroundStyle(.secondary)
                } else {
                    TypeCode { dismiss() }
                }
                Spacer()
            }
            .navigationTitle("Pair a device")
            .toolbar { Button("Done") { dismiss() } }
        }
    }
}

private struct TypeCode: View {
    @Environment(AppModel.self) private var model
    let done: () -> Void
    @State private var devices: [FfiPairingDevice] = []
    @State private var picked: FfiPairingDevice?
    @State private var code = ""
    @State private var error: String?
    @State private var busy = false

    var body: some View {
        List {
            Section("Devices showing a code") {
                if devices.isEmpty { Text("Looking… On the other device, choose Show a code.").foregroundStyle(.secondary) }
                ForEach(devices, id: \.id) { d in
                    Button { picked = d } label: {
                        HStack {
                            Text(d.name)
                            Spacer()
                            if picked?.id == d.id { Image(systemName: "checkmark") }
                        }
                    }
                }
            }
            if picked != nil {
                Section("Code") {
                    TextField("8 digits", text: $code).keyboardType(.numberPad)
                    Button(busy ? "Pairing…" : "Pair") {
                        guard let d = picked else { return }
                        busy = true
                        Task {
                            error = await model.pair(device: d, code: code)
                            busy = false
                            if error == nil { done() }
                        }
                    }
                    .disabled(busy || code.filter(\.isNumber).count != 8)
                    if let error { Text(error).foregroundStyle(.red) }
                }
            }
        }
        .task {
            while !Task.isCancelled {
                devices = model.node?.pairingDevices() ?? []
                try? await Task.sleep(for: .seconds(2))
            }
        }
    }
}

/// The camera, reporting the first `ferry://pair` QR code it sees.
private struct QRScanner: UIViewControllerRepresentable {
    let found: (String) -> Void

    func makeUIViewController(context: Context) -> ScannerController {
        let c = ScannerController()
        c.found = found
        return c
    }

    func updateUIViewController(_ c: ScannerController, context: Context) {}
}

final class ScannerController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    var found: ((String) -> Void)?
    private let session = AVCaptureSession()
    private var done = false

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        guard let cam = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: cam), session.canAddInput(input) else { return }
        session.addInput(input)
        let out = AVCaptureMetadataOutput()
        guard session.canAddOutput(out) else { return }
        session.addOutput(out)
        out.setMetadataObjectsDelegate(self, queue: .main)
        out.metadataObjectTypes = [.qr]
        let preview = AVCaptureVideoPreviewLayer(session: session)
        preview.videoGravity = .resizeAspectFill
        preview.frame = view.bounds
        view.layer.addSublayer(preview)
        let s = session
        DispatchQueue.global(qos: .userInitiated).async { s.startRunning() }
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        view.layer.sublayers?.first?.frame = view.bounds
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        let s = session
        DispatchQueue.global(qos: .userInitiated).async { s.stopRunning() }
    }

    nonisolated func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject],
                                    from connection: AVCaptureConnection) {
        MainActor.assumeIsolated {
            guard !done, let qr = objects.first as? AVMetadataMachineReadableCodeObject,
                  let s = qr.stringValue, s.hasPrefix("ferry://pair") else { return }
            done = true
            found?(s)
        }
    }
}
