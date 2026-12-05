import RiverPilotKit
import Foundation
import UIKit

/// What this iPhone tells the River Pilot it pairs with, for the computer's list
/// of paired devices: its model, system and app version with every hello,
/// and a name with a pairing claim.
enum DeviceDescription {
    static func current(bundle: Bundle = .main) -> PhoneDeviceInfo {
        let device = UIDevice.current
        return PhoneDeviceInfo(
            platform: "ios",
            model: modelName(hardwareIdentifier()),
            os: "\(device.systemName) \(device.systemVersion)",
            appVersion: BuildInfo(bundle: bundle).label)
    }

    /// The name a pairing claim gives: the phone's own name where iOS tells
    /// it, otherwise its model. Since iOS 16 an app without Apple's
    /// user-assigned-device-name entitlement reads only "iPhone"; the
    /// computer can rename the phone in its list.
    static func claimName(deviceName: String = UIDevice.current.name, model: String) -> String {
        let generic: Set<String> = ["iPhone", "iPad", "iPod touch", ""]
        return generic.contains(deviceName.trimmingCharacters(in: .whitespaces)) ? model : deviceName
    }

    /// Such as "iPhone18,1": the hardware's identifier, or on the
    /// simulator the identifier of the model it simulates.
    static func hardwareIdentifier(environment: [String: String] = ProcessInfo.processInfo.environment) -> String {
        if let simulated = environment["SIMULATOR_MODEL_IDENTIFIER"], !simulated.isEmpty { return simulated }
        var system = utsname()
        uname(&system)
        return withUnsafeBytes(of: &system.machine) { bytes in
            String(decoding: bytes.prefix { $0 != 0 }, as: UTF8.self)
        }
    }

    /// The model's name for `identifier`. A model this build does not know
    /// (an iPad running the iPhone app, a newer iPhone) is named by its
    /// family ("iPad", "iPhone", "iPod touch"), never by the raw identifier.
    static func modelName(_ identifier: String) -> String {
        if let known = models[identifier] { return known }
        for (prefix, family) in families where identifier.hasPrefix(prefix) { return family }
        return "iOS device"
    }

    /// The family of an identifier, by its prefix.
    private static let families: [(String, String)] = [("iPhone", "iPhone"), ("iPad", "iPad"), ("iPod", "iPod touch")]

    /// iPhones this app runs on (iOS 18.6 and later). Apple publishes no
    /// API for the names; a newer model shows its family until it is added
    /// here.
    private static let models: [String: String] = [
        "iPhone11,2": "iPhone XS",
        "iPhone11,4": "iPhone XS Max",
        "iPhone11,6": "iPhone XS Max",
        "iPhone11,8": "iPhone XR",
        "iPhone12,1": "iPhone 11",
        "iPhone12,3": "iPhone 11 Pro",
        "iPhone12,5": "iPhone 11 Pro Max",
        "iPhone12,8": "iPhone SE (2nd generation)",
        "iPhone13,1": "iPhone 12 mini",
        "iPhone13,2": "iPhone 12",
        "iPhone13,3": "iPhone 12 Pro",
        "iPhone13,4": "iPhone 12 Pro Max",
        "iPhone14,2": "iPhone 13 Pro",
        "iPhone14,3": "iPhone 13 Pro Max",
        "iPhone14,4": "iPhone 13 mini",
        "iPhone14,5": "iPhone 13",
        "iPhone14,6": "iPhone SE (3rd generation)",
        "iPhone14,7": "iPhone 14",
        "iPhone14,8": "iPhone 14 Plus",
        "iPhone15,2": "iPhone 14 Pro",
        "iPhone15,3": "iPhone 14 Pro Max",
        "iPhone15,4": "iPhone 15",
        "iPhone15,5": "iPhone 15 Plus",
        "iPhone16,1": "iPhone 15 Pro",
        "iPhone16,2": "iPhone 15 Pro Max",
        "iPhone17,1": "iPhone 16 Pro",
        "iPhone17,2": "iPhone 16 Pro Max",
        "iPhone17,3": "iPhone 16",
        "iPhone17,4": "iPhone 16 Plus",
        "iPhone17,5": "iPhone 16e",
        "iPhone18,1": "iPhone 17 Pro",
        "iPhone18,2": "iPhone 17 Pro Max",
        "iPhone18,3": "iPhone 17",
        "iPhone18,4": "iPhone Air",
    ]
}
