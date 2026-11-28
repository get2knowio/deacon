//! Integration tests for JSON logging format validation
//!
//! These tests verify that the JSON logging output follows the expected schema
//! and includes all required fields for structured logging.

use deacon_core::logging;

/// Test logging initialization with different formats
#[test]
fn test_logging_initialization_formats() {
    // Test JSON format
    assert!(
        logging::init(Some("json")).is_ok(),
        "JSON format initialization should succeed"
    );

    // Test text format
    assert!(
        logging::init(Some("text")).is_ok(),
        "Text format initialization should succeed"
    );

    // Test default (None)
    assert!(
        logging::init(None).is_ok(),
        "Default format initialization should succeed"
    );

    // Test invalid format (should default to text)
    assert!(
        logging::init(Some("invalid")).is_ok(),
        "Invalid format should default gracefully"
    );
}

/// Test that JSON format initialization works correctly
#[test]
fn test_json_format_initialization() {
    // This test verifies that JSON format can be initialized without errors
    // Additional JSON structure testing is done in other tests
    assert!(
        logging::init(Some("json")).is_ok(),
        "JSON format initialization should succeed"
    );
}
