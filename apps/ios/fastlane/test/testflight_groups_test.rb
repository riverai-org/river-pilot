# frozen_string_literal: true

# ruby apps/ios/fastlane/test/testflight_groups_test.rb
require "minitest/autorun"
require "stringio"
require "tempfile"
require_relative "../lib/testflight_groups"

class TestFlightGroupsTest < Minitest::Test
  Group = Struct.new(:name, :is_internal_group, :has_access_to_all_builds, keyword_init: true)

  INTERNAL_ALL = Group.new(name: "Staff", is_internal_group: true, has_access_to_all_builds: true)
  INTERNAL = Group.new(name: "Picked (team)", is_internal_group: true, has_access_to_all_builds: false)
  EXTERNAL = Group.new(name: "River Pilot open source", is_internal_group: false, has_access_to_all_builds: false)
  ALL = [INTERNAL_ALL, INTERNAL, EXTERNAL].freeze

  def steps(groups, external_state, already: [], in_review: [])
    RiverPilotTestFlight.steps(groups: groups, in_group: ->(group) { already.include?(group) },
                          external_state: external_state, in_review: in_review)
                   .map { |step, group| group ? [step, group.name] : [step] }
  end

  def test_no_names_name_no_group
    assert_equal [], RiverPilotTestFlight.groups_named(ALL, nil)
    assert_equal [], RiverPilotTestFlight.groups_named(ALL, " , ,")
    assert_equal [], steps([], "READY_FOR_BETA_SUBMISSION")
  end

  def test_names_find_their_groups_exactly_in_order_once
    assert_equal [EXTERNAL, INTERNAL],
                 RiverPilotTestFlight.groups_named(ALL, " River Pilot open source ,Picked (team), River Pilot open source")
    error = assert_raises(RiverPilotTestFlight::Error) { RiverPilotTestFlight.groups_named(ALL, "Picked (team),river-pilot open source") }
    assert_match(/names river-pilot open source, but the app has no TestFlight group of that name \(it has: Picked \(team\), River Pilot open source, Staff\)/,
                 error.message)
  end

  def test_an_app_without_groups_says_so
    error = assert_raises(RiverPilotTestFlight::Error) { RiverPilotTestFlight.groups_named([], "Testers") }
    assert_match(/it has: none/, error.message)
  end

  def test_two_groups_of_one_name_are_refused
    twin = Group.new(name: "Picked (team)", is_internal_group: false, has_access_to_all_builds: false)
    assert_raises(RiverPilotTestFlight::Error) { RiverPilotTestFlight.groups_named([INTERNAL, twin], "Picked (team)") }
  end

  def test_internal_groups_get_the_build_then_it_is_submitted_once_then_external_groups_get_it
    assert_equal [[:what_to_test], [:add, "Picked (team)"], [:submit], [:add, "River Pilot open source"]],
                 steps([EXTERNAL, INTERNAL], "READY_FOR_BETA_SUBMISSION")
  end

  def test_while_another_build_of_the_version_is_in_review_only_internal_groups_get_it
    assert_equal [[:what_to_test], [:add, "Picked (team)"]],
                 steps([EXTERNAL, INTERNAL], "READY_FOR_BETA_SUBMISSION", in_review: ["20"])
    assert_equal [[:what_to_test]], steps([EXTERNAL], "READY_FOR_BETA_SUBMISSION", in_review: ["20"])
  end

  def test_a_build_already_submitted_joins_its_external_groups_whatever_else_is_in_review
    assert_equal [[:what_to_test], [:add, "Picked (team)"], [:add, "River Pilot open source"]],
                 steps([EXTERNAL, INTERNAL], "WAITING_FOR_BETA_REVIEW", in_review: ["20"])
  end

  def test_a_build_already_submitted_or_approved_is_not_submitted_again
    %w[WAITING_FOR_BETA_REVIEW IN_BETA_REVIEW BETA_APPROVED IN_BETA_TESTING].each do |state|
      assert_equal [[:what_to_test], [:add, "River Pilot open source"]], steps([EXTERNAL], state)
    end
    assert_equal [[:what_to_test]], steps([EXTERNAL], "BETA_APPROVED", already: [EXTERNAL])
  end

  def test_internal_groups_alone_are_never_submitted_for_review
    assert_equal [[:what_to_test], [:add, "Picked (team)"]], steps([INTERNAL, INTERNAL_ALL], "READY_FOR_BETA_SUBMISSION")
  end

  def test_a_group_that_has_the_build_or_gets_every_build_is_not_added_to
    assert_equal [[:what_to_test], [:add, "River Pilot open source"]],
                 steps([INTERNAL_ALL, INTERNAL, EXTERNAL], "BETA_APPROVED", already: [INTERNAL])
  end

  def test_internal_groups_or_none_are_testable_once_processed
    assert_equal :testable, RiverPilotTestFlight.outcome(groups: [], internal_state: "READY_FOR_BETA_TESTING", external_state: nil)
    assert_equal :testable, RiverPilotTestFlight.outcome(groups: [INTERNAL], internal_state: "IN_BETA_TESTING", external_state: nil)
    error = assert_raises(RiverPilotTestFlight::Error) do
      RiverPilotTestFlight.outcome(groups: [], internal_state: "PROCESSING_EXCEPTION", external_state: nil)
    end
    assert_match(/PROCESSING_EXCEPTION, not testable/, error.message)
    assert_raises(RiverPilotTestFlight::Error) { RiverPilotTestFlight.outcome(groups: [INTERNAL], internal_state: nil, external_state: nil) }
  end

  def test_external_groups_wait_on_review_then_are_testable
    ready = "READY_FOR_BETA_TESTING"
    %w[WAITING_FOR_BETA_REVIEW IN_BETA_REVIEW].each do |state|
      assert_equal :in_review, RiverPilotTestFlight.outcome(groups: [INTERNAL, EXTERNAL], internal_state: ready, external_state: state)
    end
    %w[BETA_APPROVED IN_BETA_TESTING READY_FOR_BETA_TESTING].each do |state|
      assert_equal :testable, RiverPilotTestFlight.outcome(groups: [INTERNAL, EXTERNAL], internal_state: ready, external_state: state)
    end
  end

  def test_an_unsubmitted_build_waits_while_another_build_of_its_version_is_in_review
    ready = "READY_FOR_BETA_TESTING"
    assert_equal :waits, RiverPilotTestFlight.outcome(groups: [INTERNAL, EXTERNAL], internal_state: ready,
                                                 external_state: "READY_FOR_BETA_SUBMISSION", in_review: ["20"])
    assert_equal :testable, RiverPilotTestFlight.outcome(groups: [INTERNAL], internal_state: ready,
                                                    external_state: "READY_FOR_BETA_SUBMISSION", in_review: ["20"])
    assert_raises(RiverPilotTestFlight::Error) do
      RiverPilotTestFlight.outcome(groups: [EXTERNAL], internal_state: ready, external_state: "BETA_REJECTED", in_review: ["20"])
    end
  end

  def test_an_external_build_left_unsubmitted_or_rejected_fails
    %w[READY_FOR_BETA_SUBMISSION BETA_REJECTED MISSING_EXPORT_COMPLIANCE EXPIRED].each do |state|
      error = assert_raises(RiverPilotTestFlight::Error) do
        RiverPilotTestFlight.outcome(groups: [INTERNAL, EXTERNAL], internal_state: "READY_FOR_BETA_TESTING", external_state: state)
      end
      assert_match(/#{state} for the external group River Pilot open source,/, error.message)
    end
  end

  def test_the_upload_distributes_to_no_group_by_itself
    options = RiverPilotTestFlight.upload_options(api_key: :key, app_identifier: "example.app", ipa: "RiverPilot.ipa")
    assert_equal true, options[:skip_submission], "Pilot would add the groups PILOT_GROUPS names"
    assert_equal false, options[:distribute_external]
    assert_equal false, options[:skip_waiting_for_build_processing]
    refute options.key?(:groups)
    assert_equal "RiverPilot.ipa", options[:ipa]
  end

  def test_what_to_test_names_the_version_and_commit
    text = RiverPilotTestFlight.what_to_test(
      version: "1.0.1", build_number: 22, repository: "example/river-pilot",
      sha: "0123456789abcdef0123", subject: "ios: Settings → Privacy (#12)"
    )
    assert_equal "River Pilot 1.0.1 (22), built from example/river-pilot at 0123456789ab: ios: Settings → Privacy (#12)", text
    bare = RiverPilotTestFlight.what_to_test(version: "1.0.1", build_number: 22, repository: "example/river-pilot", sha: "abc", subject: " ")
    assert_equal "River Pilot 1.0.1 (22), built from example/river-pilot at abc", bare
  end

  def test_mask_group_names_masks_every_fetched_group_even_when_subset_or_unset
    subset_io = StringIO.new
    masked = RiverPilotTestFlight.mask_group_names(
      ALL, "River Pilot open source", io: subset_io, env: { "GITHUB_ACTIONS" => "true" }
    )
    assert_equal ["Staff", "Picked (team)", "River Pilot open source"], masked
    assert_equal(
      "::add-mask::Staff\n::add-mask::Picked (team)\n::add-mask::River Pilot open source\n",
      subset_io.string
    )

    unset_io = StringIO.new
    unset_masked = RiverPilotTestFlight.mask_group_names(
      ALL, nil, io: unset_io, env: { "GITHUB_ACTIONS" => "true" }
    )
    assert_equal ["Staff", "Picked (team)", "River Pilot open source"], unset_masked
    assert_equal subset_io.string, unset_io.string
  end

  def test_mask_group_names_emits_nothing_outside_github_actions
    io = StringIO.new
    assert_equal [], RiverPilotTestFlight.mask_group_names(ALL, "Picked (team)", io: io, env: {})
    assert_equal "", io.string
  end

  def test_mask_group_names_deduplicates_and_sanitizes_newlines
    io = StringIO.new
    extra = Group.new(name: "LineOne\nLineTwo", is_internal_group: true, has_access_to_all_builds: false)
    masked = RiverPilotTestFlight.mask_group_names(
      [INTERNAL, extra], " Picked (team) , ExtraGroup , ", io: io, env: { "GITHUB_ACTIONS" => "true" }
    )
    assert_equal ["Picked (team)", "LineOne", "LineTwo", "ExtraGroup"], masked
    assert_equal(
      "::add-mask::Picked (team)\n::add-mask::LineOne\n::add-mask::LineTwo\n::add-mask::ExtraGroup\n",
      io.string
    )
  end

  def test_mask_group_names_escapes_workflow_command_percent_and_control_chars
    io = StringIO.new
    pct = Group.new(name: "QA %25 cohort", is_internal_group: true, has_access_to_all_builds: false)
    masked = RiverPilotTestFlight.mask_group_names([pct], nil, io: io, env: { "GITHUB_ACTIONS" => "true" })
    assert_equal ["QA %25 cohort"], masked
    assert_equal "::add-mask::QA %2525 cohort\n", io.string
    decoded = io.string.sub(/\A::add-mask::/, "").chomp.gsub("%0A", "\n").gsub("%0D", "\r").gsub("%25", "%")
    assert_equal "QA %25 cohort", decoded
    assert_equal "a%2525%0Db%0Ac", RiverPilotTestFlight.escape_workflow_command_data("a%25\rb\nc")
  end

  def test_app_store_identifier_reads_xcconfig_and_rejects_invalid_values
    Tempfile.create(["AppStore", ".xcconfig"]) do |file|
      file.write("// comment\nPRODUCT_BUNDLE_IDENTIFIER = com.example.store\n")
      file.flush
      assert_equal "com.example.store", RiverPilotTestFlight.app_store_identifier(file.path)
    end
    Tempfile.create(["Empty", ".xcconfig"]) do |file|
      file.write("// no bundle id\n")
      file.flush
      assert_raises(RiverPilotTestFlight::Error) { RiverPilotTestFlight.app_store_identifier(file.path) }
    end
    Tempfile.create(["Invalid", ".xcconfig"]) do |file|
      file.write("PRODUCT_BUNDLE_IDENTIFIER = bad id\n")
      file.flush
      assert_raises(RiverPilotTestFlight::Error) { RiverPilotTestFlight.app_store_identifier(file.path) }
    end
    assert_match(/\A[a-z0-9.-]+\z/, RiverPilotTestFlight.app_store_identifier)
  end
end
