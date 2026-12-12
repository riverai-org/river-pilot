# frozen_string_literal: true

# Checks the match repository's secrets without building, signing or
# publishing: decrypts the App Store profile for the bundle ID in
# AppStore.xcconfig and the
# distribution certificates in a checkout of the match repository with the
# match passphrase (MATCH_PASSWORD), in memory, with fastlane's own
# decryption, and checks that each is what it should be. Prints file names,
# certificate subjects and expiry dates, and the profile's name; no key or
# password. Exits non-zero when anything fails to decrypt or parse.
#
#   bundle exec ruby scripts/check-match-secrets.rb <match repository checkout>
#
# Run by .github/workflows/river-pilot-mobile-secrets-check.yml.

require "match"
require "openssl"
require_relative "../fastlane/lib/testflight_groups"

APP_IDENTIFIER = RiverPilotTestFlight.app_store_identifier

checkout = ARGV.fetch(0) { abort("usage: check-match-secrets.rb <match repository checkout>") }
password = ENV.fetch("MATCH_PASSWORD", "")
abort("MATCH_PASSWORD is empty") if password.empty?

decryption = Match::Encryption::MatchDataEncryption.new
decrypt = lambda do |path|
  decryption.decrypt(base64encoded_encrypted: File.read(path), password: password)
rescue StandardError => e
  abort("#{File.basename(path)} does not decrypt with MATCH_PASSWORD (#{e.class})")
end

profiles = Dir.glob(File.join(checkout, "**", "profiles", "appstore", "AppStore_#{APP_IDENTIFIER}.mobileprovision"))
abort("The match repository has no App Store profile for #{APP_IDENTIFIER}") if profiles.empty?
profiles.each do |path|
  plist = decrypt.call(path).b[/<\?xml.*<\/plist>/m]
  abort("#{File.basename(path)} decrypts to something that is not a provisioning profile") if plist.nil?
  name = plist[%r{<key>Name</key>\s*<string>([^<]*)</string>}, 1]
  expires = plist[%r{<key>ExpirationDate</key>\s*<date>([^<]*)</date>}, 1]
  abort("#{File.basename(path)} is not #{APP_IDENTIFIER}'s profile") unless plist.include?(".#{APP_IDENTIFIER}<")
  puts "profile #{File.basename(path)}: #{name}, expires #{expires}"
end

certificates = Dir.glob(File.join(checkout, "**", "certs", "distribution", "*.cer"))
abort("The match repository has no distribution certificate") if certificates.empty?
certificates.each do |path|
  certificate = begin
    OpenSSL::X509::Certificate.new(decrypt.call(path))
  rescue OpenSSL::X509::CertificateError
    abort("#{File.basename(path)} decrypts to something that is not a certificate")
  end
  puts "certificate #{File.basename(path)}: #{certificate.subject.to_a.find { |k, _| k == 'CN' }&.at(1)}, " \
       "expires #{certificate.not_after.utc.strftime('%F')}"
end

puts "MATCH_PASSWORD decrypts #{profiles.size} profile(s) and #{certificates.size} certificate(s)"
