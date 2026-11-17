import SwiftUI

struct ChatWaiting: View {
    let title: String
    @State private var delayed = false
    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(title).textStyle(.body).foregroundStyle(P.text2)
            Text("Loading conversation…").textStyle(.small).foregroundStyle(P.text3)
                .opacity(delayed ? 1 : 0)
                .accessibilityHidden(!delayed)
        }
        .frame(maxWidth: .infinity, minHeight: 200, alignment: .center)
        .task {
            do { try await Task.sleep(for: .milliseconds(150)) } catch { return }
            delayed = true
        }
    }
}
