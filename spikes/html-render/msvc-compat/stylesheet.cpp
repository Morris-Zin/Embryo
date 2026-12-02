#include "html.h"
#include "stylesheet.h"
#include "document.h"

// litehtml-sys 0.2.5 calls this specialization from its C wrapper, while
// upstream only instantiates the string overload in its implementation.
template<>
void litehtml::css::parse_css_stylesheet<const char*>(
    const char* const& text,
    litehtml::string base_url,
    litehtml::document::ptr doc,
    litehtml::media_query_list_list::ptr media,
    bool top_level)
{
    parse_css_stylesheet(litehtml::string(text), base_url, doc, media, top_level);
}
