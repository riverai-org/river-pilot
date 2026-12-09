<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleDisplayName</key>
	<string>River Pilot</string>
	<key>CFBundleExecutable</key>
	<string>river-pilot</string>
	<key>CFBundleIdentifier</key>
	<string>ai.river.pilot</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>River Pilot</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>0.0.0</string>
	<key>CFBundleVersion</key>
	<string>@RIVER_PILOT_BUNDLE_VERSION@</string>
	<key>RiverPilotBuildID</key>
	<string>@RIVER_PILOT_BUILD_ID@</string>
	<key>RiverPilotBuildTimestamp</key>
	<string>@RIVER_PILOT_BUILD_TIMESTAMP@</string>
	<key>RiverPilotVersion</key>
	<string>@RIVER_PILOT_VERSION@</string>
	<key>RiverPilotCapabilities</key>
	<array>
		<string>bg_verify_sweep</string>
		<string>migration_recovery</string>
		<string>river_pilot_events</string>
	</array>
	<!-- river-pilot://thread/… links open a thread at its question (docs/daemon-and-cli.md, "Links into River Pilot"). -->
	<key>CFBundleURLTypes</key>
	<array>
		<dict>
			<key>CFBundleURLName</key>
			<string>ai.river.pilot.link</string>
			<key>CFBundleURLSchemes</key>
			<array>
				<string>river-pilot</string>
			</array>
		</dict>
	</array>
	<key>CFBundleIconName</key>
	<string>Pilot</string>
	<key>CFBundleIconFile</key>
	<string>icon.icns</string>
	<key>CSResourcesFileMapped</key>
	<true/>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.developer-tools</string>
	<key>LSMinimumSystemVersion</key>
	<string>14.0</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSAppTransportSecurity</key>
	<dict>
		<key>NSAllowsArbitraryLoadsInWebContent</key>
		<true/>
	</dict>
</dict>
</plist>
