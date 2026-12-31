use grusmi_driver_llm::completions::Dialect;
use grusmi_driver_llm::wire::LimitField;
use grusmi_driver_openai::OpenAiDialect;

#[test]
fn only_openai_itself_takes_max_completion_tokens_by_default() {
    for (base_url, field) in [
        ("https://api.openai.com/v1", LimitField::MaxCompletionTokens),
        (
            "https://API.OpenAI.com:443/v1",
            LimitField::MaxCompletionTokens,
        ),
        ("http://localhost:11434/v1", LimitField::MaxTokens),
        (
            "https://api.openai.com.example.com/v1",
            LimitField::MaxTokens,
        ),
        (
            "https://example.com/api.openai.com/v1",
            LimitField::MaxTokens,
        ),
        ("not a url", LimitField::MaxTokens),
    ] {
        assert_eq!(OpenAiDialect::limit_field(base_url), field, "{base_url}");
    }
}
