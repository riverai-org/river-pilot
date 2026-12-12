# frozen_string_literal: true

# The TestFlight groups an upload joins, and what it takes to bring a processed
# build to their testers. Plain Ruby with no fastlane in it, so
# test/testflight_groups_test.rb runs it alone; the Fastfile makes the App Store
# Connect calls.
module RiverPilotTestFlight
  # External states in which an external group's testers can install the build.
  EXTERNAL_TESTABLE = %w[READY_FOR_BETA_TESTING IN_BETA_TESTING BETA_APPROVED].freeze
  # External states in which Apple's Beta App Review still has the build.
  EXTERNAL_IN_REVIEW = %w[WAITING_FOR_BETA_REVIEW IN_BETA_REVIEW].freeze
  # External states that settle by themselves once processing finishes.
  EXTERNAL_SETTLING = %w[PROCESSING].freeze
  # Internal states in which an internal group's testers can install the build.
  INTERNAL_TESTABLE = %w[READY_FOR_BETA_TESTING IN_BETA_TESTING].freeze

  class Error < StandardError; end

  module_function

  # upload_to_testflight's options: it uploads the build and waits for App
  # Store Connect to process it, and nothing more. skip_submission stops
  # Pilot before it distributes, so no group reaches it from Pilot's own
  # settings, such as a PILOT_GROUPS in the environment; the lane adds the
  # build to the groups IOS_TESTFLIGHT_GROUPS names itself.
  def upload_options(api_key:, app_identifier:, ipa:)
    {
      api_key: api_key,
      app_identifier: app_identifier,
      ipa: ipa,
      distribute_external: false,
      skip_submission: true,
      skip_waiting_for_build_processing: false,
      wait_processing_timeout_duration: 2_400
    }
  end

  # Escapes GitHub Actions workflow-command data (% -> %25, CR -> %0D, LF -> %0A)
  # so the runner decodes the exact original value when registering a log mask.
  def escape_workflow_command_data(value)
    value.to_s.gsub("%", "%25").gsub("\r", "%0D").gsub("\n", "%0A")
  end

  # Registers GitHub Actions log masks for every TestFlight group fetched from
  # App Store Connect plus any configured names in `IOS_TESTFLIGHT_GROUPS`, so
  # internal or unselected group names never appear in public workflow logs.
  def mask_group_names(groups, names = nil, io: $stdout, env: ENV)
    return [] unless env["GITHUB_ACTIONS"] == "true"

    candidates = groups.map { |group| group.name.to_s } + names.to_s.split(",")
    masked = []
    seen = {}
    candidates.each do |raw|
      raw.to_s.split(/[\r\n]+/).each do |line|
        value = line.strip
        next if value.empty? || seen[value]

        seen[value] = true
        io.write("::add-mask::#{escape_workflow_command_data(value)}\n")
        masked << value
      end
    end
    io.flush if io.respond_to?(:flush)
    masked
  end

  # The groups of `groups` (objects with `name`) that `names`, a comma-separated
  # list such as IOS_TESTFLIGHT_GROUPS, names, in its order. Empty when it names
  # none: the build then joins no group.
  def groups_named(groups, names)
    wanted = names.to_s.split(",").map(&:strip).reject(&:empty?).uniq
    known = groups.map(&:name).sort.join(", ")
    wanted.map do |name|
      found = groups.select { |group| group.name == name }
      if found.empty?
        raise Error, "IOS_TESTFLIGHT_GROUPS names #{name}, but the app has no TestFlight group of that name " \
                     "(it has: #{known.empty? ? 'none' : known}). Create the group in App Store Connect, " \
                     "or correct the variable (apps/ios/README.md)."
      end
      raise Error, "The app has #{found.size} TestFlight groups named #{name}; rename all but one." if found.size > 1

      found.first
    end
  end

  # What brings a processed build to `groups`, in order, as [step, group]:
  # - [:what_to_test, nil] sets the build's "What to Test", which testers
  #   read and Beta App Review requires;
  # - [:add, group] for each internal group, which needs no review;
  # - [:submit, nil] sends it to Beta App Review once, which an external
  #   group needs before its testers can install it;
  # - [:add, group] for each external group, once the build is submitted.
  # A group that already has the build or gets every build is not added to.
  # `in_group` tells whether a group already has the build; `external_state`
  # is the build's external beta state, read only when a group is external;
  # `in_review` lists the other builds of its version in Beta App Review,
  # which Apple lets take only one build of a version at a time: while it
  # is not empty, an unsubmitted build waits, and the external groups with it.
  def steps(groups:, in_group:, external_state:, in_review: [])
    return [] if groups.empty?

    internal, external = groups.partition(&:is_internal_group)
    adds = ->(list) { list.reject { |group| in_group.call(group) || group.has_access_to_all_builds }.map { |group| [:add, group] } }
    steps = [[:what_to_test, nil]] + adds.call(internal)
    return steps if external.empty?

    if external_state == "READY_FOR_BETA_SUBMISSION"
      return steps unless in_review.empty?

      steps << [:submit, nil]
    end
    steps + adds.call(external)
  end

  # Where the build stands once the steps ran: :testable when every group's
  # testers can install it, :in_review while Apple reviews it for the
  # external groups, :waits while another build of its version is in review
  # and this one could not be submitted. Raises when none holds.
  def outcome(groups:, internal_state:, external_state:, in_review: [])
    unless INTERNAL_TESTABLE.include?(internal_state)
      raise Error, "The build is #{internal_state || 'missing its beta detail'}, not testable"
    end
    external = groups.reject(&:is_internal_group)
    return :testable if external.empty? || EXTERNAL_TESTABLE.include?(external_state)
    return :in_review if EXTERNAL_IN_REVIEW.include?(external_state)
    return :waits if external_state == "READY_FOR_BETA_SUBMISSION" && !in_review.empty?

    raise Error, "The build is #{external_state || 'missing its beta detail'} for the external group " \
                 "#{external.map(&:name).join(', ')}, so its testers cannot install it"
  end

  # The build's "What to Test": its version and the commit it was built from.
  # The Fastfile strips what App Store Connect refuses with fastlane's own
  # sanitizer, as Pilot does a changelog.
  def what_to_test(version:, build_number:, repository:, sha:, subject:)
    text = "River Pilot #{version} (#{build_number}), built from #{repository} at #{sha.to_s[0, 12]}"
    subject = subject.to_s.strip
    subject.empty? ? text : "#{text}: #{subject}"
  end

  # Reads PRODUCT_BUNDLE_IDENTIFIER from AppStore.xcconfig, the single source of
  # truth shared by the Release Xcode configuration and the release scripts.
  def app_store_identifier(path = File.expand_path("../../AppStore.xcconfig", __dir__))
    line = File.readlines(path, chomp: true).find { |entry| entry.match?(/\A\s*PRODUCT_BUNDLE_IDENTIFIER\s*=/) }
    value = line&.split("=", 2)&.last&.strip
    if value.nil? || value.empty? || !value.match?(/\A[A-Za-z0-9.-]+\z/)
      raise Error, "Missing or invalid PRODUCT_BUNDLE_IDENTIFIER in #{path}"
    end

    value
  end
end
