//! Apple's platforms as the dev tools name them: the SDK name (`-sdk`, SDKROOT), the .platform / .sdk dir, clang's OS,
//! xcodebuild's `-destination platform=` and `-showsdks` names, the deployment target setting. In `-showsdks` order.

pub struct Platform {
    /// iphonesimulator
    pub sdk: &'static str,
    /// iPhoneSimulator (.platform, .sdk)
    pub dir: &'static str,
    /// ios (a target triple's OS)
    pub os: &'static str,
    /// iOS (xcodebuild's platform name, "Simulator" added for a simulator)
    pub name: &'static str,
    pub sim: bool,
    pub deployment: &'static str,
}

const fn p(sdk: &'static str, dir: &'static str, os: &'static str, name: &'static str, sim: bool, deployment: &'static str) -> Platform {
    Platform { sdk, dir, os, name, sim, deployment }
}

pub const ALL: [Platform; 9] = [
    p("iphoneos", "iPhoneOS", "ios", "iOS", false, "IPHONEOS_DEPLOYMENT_TARGET"),
    p("iphonesimulator", "iPhoneSimulator", "ios", "iOS", true, "IPHONEOS_DEPLOYMENT_TARGET"),
    p("appletvos", "AppleTVOS", "tvos", "tvOS", false, "TVOS_DEPLOYMENT_TARGET"),
    p("appletvsimulator", "AppleTVSimulator", "tvos", "tvOS", true, "TVOS_DEPLOYMENT_TARGET"),
    p("watchos", "WatchOS", "watchos", "watchOS", false, "WATCHOS_DEPLOYMENT_TARGET"),
    p("watchsimulator", "WatchSimulator", "watchos", "watchOS", true, "WATCHOS_DEPLOYMENT_TARGET"),
    p("xros", "XROS", "xros", "visionOS", false, "XROS_DEPLOYMENT_TARGET"),
    p("xrsimulator", "XRSimulator", "xros", "visionOS", true, "XROS_DEPLOYMENT_TARGET"),
    p("macosx", "MacOSX", "macos", "macOS", false, "MACOSX_DEPLOYMENT_TARGET"),
];

impl Platform {
    /// `-destination platform=`: iOS Simulator
    pub fn destination(&self) -> String {
        if self.sim { format!("{} Simulator", self.name) } else { self.name.into() }
    }

    /// `-showsdks`' title: Simulator - iOS
    pub fn title(&self) -> String {
        if self.sim { format!("Simulator - {}", self.name) } else { self.name.into() }
    }

    /// clang's OS in a target triple: ios-simulator
    pub fn triple_os(&self) -> String {
        if self.sim { format!("{}-simulator", self.os) } else { self.os.into() }
    }
}

/// The platform of an SDK name, or of a name that starts with one (iphonesimulator27.2)
pub fn of_sdk(sdk: &str) -> Option<&'static Platform> {
    ALL.iter().find(|p| sdk.starts_with(p.sdk))
}

/// The platform of a dir name, or of a name that starts with one (iPhoneSimulator27.2.sdk)
pub fn of_dir(dir: &str) -> Option<&'static Platform> {
    ALL.iter().find(|p| dir.starts_with(p.dir))
}

/// The platform `-destination platform=NAME` names ("xrOS Simulator": visionOS's earlier name)
pub fn of_destination(name: &str) -> Option<&'static Platform> {
    let name = if name == "xrOS Simulator" { "visionOS Simulator" } else { name };
    ALL.iter().find(|p| p.destination() == name)
}

/// A simulator SDK's platform dir (iphonesimulator -> iPhoneSimulator)
pub fn sim_dir(sdk: &str) -> Option<&'static str> {
    ALL.iter().find(|p| p.sim && p.sdk == sdk).map(|p| p.dir)
}
