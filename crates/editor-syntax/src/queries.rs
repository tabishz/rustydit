//! Hand-authored tree-sitter queries per language.
//!
//! Highlight captures use the stable scope vocabulary directly (`@keyword`,
//! `@type`, `@string`, `@comment`, `@function`, `@variable`, `@constant`,
//! `@number`, `@property`, `@label`, `@punctuation`) so the UI layer can map
//! scope strings to theme colours without knowing capture-name conventions.
//! Symbol captures use `@name.<kind>` (see `symbol_kind_from_suffix`).
//! Folding captures use `@fold`.
//!
//! Patterns are deliberately small and predicate-free: they run through a
//! plain `QueryCursor`, and every node kind/field used here was checked
//! against the pinned grammars' `node-types.json`. A unit test recompiles
//! every query so a grammar bump that renames a node fails loudly.

pub(crate) struct LangQueries {
    pub highlight: tree_sitter::Query,
    pub symbols: tree_sitter::Query,
    pub folding: tree_sitter::Query,
}

pub(crate) fn compile(
    language: &tree_sitter::Language,
    highlight: &str,
    symbols: &str,
    folding: &str,
) -> Result<LangQueries, String> {
    let highlight_q =
        tree_sitter::Query::new(language, highlight).map_err(|e| format!("highlight: {e:?}"))?;
    let symbols_q =
        tree_sitter::Query::new(language, symbols).map_err(|e| format!("symbols: {e:?}"))?;
    let folding_q =
        tree_sitter::Query::new(language, folding).map_err(|e| format!("folding: {e:?}"))?;
    Ok(LangQueries {
        highlight: highlight_q,
        symbols: symbols_q,
        folding: folding_q,
    })
}

pub(crate) fn rust_highlight() -> &'static str {
    r#"
["fn" "let" "pub" "struct" "enum" "trait" "impl" "type" "mod" "use" "match"
 "if" "else" "for" "while" "loop" "return" "break" "continue" "move" "const"
 "static" "unsafe" "async" "await" "ref" "where" "as" "in" "dyn"] @keyword
(mutable_specifier) @keyword
(primitive_type) @type
(type_identifier) @type
(line_comment) @comment
(block_comment) @comment
(string_literal) @string
(char_literal) @string
(integer_literal) @number
(float_literal) @number
(boolean_literal) @constant
(field_identifier) @property
(lifetime) @type
(function_item name: (identifier) @function)
(call_expression function: (identifier) @function)
(call_expression function: (field_expression field: (field_identifier) @function))
(macro_invocation macro: (identifier) @function)
"#
}

pub(crate) fn rust_symbols() -> &'static str {
    r#"
(function_item name: (identifier) @name.function)
(struct_item name: (type_identifier) @name.struct)
(enum_item name: (type_identifier) @name.enum)
(union_item name: (type_identifier) @name.struct)
(trait_item name: (type_identifier) @name.trait)
(type_item name: (type_identifier) @name.type)
(mod_item name: (identifier) @name.module)
(const_item name: (identifier) @name.constant)
(static_item name: (identifier) @name.variable)
(macro_definition name: (identifier) @name.other)
(declaration_list (function_item name: (identifier) @name.method))
"#
}

pub(crate) fn rust_folding() -> &'static str {
    r#"
[(block) (field_declaration_list) (enum_variant_list) (declaration_list)] @fold
"#
}

pub(crate) fn typescript_highlight() -> &'static str {
    r#"
["function" "class" "interface" "type" "enum" "const" "let" "var" "import"
 "export" "from" "return" "if" "else" "for" "while" "do" "new" "typeof"
 "instanceof" "in" "of" "async" "await" "static" "extends" "implements"
 "public" "private" "protected" "readonly" "abstract" "namespace" "switch"
 "case" "break" "continue" "try" "catch" "finally" "throw" "delete" "void"
 "as" "keyof" "infer" "declare"] @keyword
(predefined_type) @type
(type_identifier) @type
(string) @string
(template_string) @string
(number) @number
(true) @constant
(false) @constant
(null) @constant
(comment) @comment
(function_declaration name: (identifier) @function)
(generator_function_declaration name: (identifier) @function)
(method_definition name: (property_identifier) @function)
(call_expression function: (identifier) @function)
(class_declaration name: (type_identifier) @type)
(variable_declarator name: (identifier) @variable)
(member_expression property: (property_identifier) @property)
"#
}

pub(crate) fn typescript_symbols() -> &'static str {
    r#"
(function_declaration name: (identifier) @name.function)
(generator_function_declaration name: (identifier) @name.function)
(class_declaration name: (type_identifier) @name.class)
(abstract_class_declaration name: (type_identifier) @name.class)
(interface_declaration name: (type_identifier) @name.interface)
(type_alias_declaration name: (type_identifier) @name.type)
(enum_declaration name: (identifier) @name.enum)
(method_definition name: (property_identifier) @name.method)
(public_field_definition name: (property_identifier) @name.variable)
(variable_declarator name: (identifier) @name.variable)
"#
}

pub(crate) fn typescript_folding() -> &'static str {
    r#"
[(statement_block) (object) (array)] @fold
"#
}

pub(crate) fn python_highlight() -> &'static str {
    r#"
["def" "class" "return" "if" "elif" "else" "for" "while" "import" "from" "as"
 "with" "try" "except" "finally" "lambda" "pass" "break" "continue" "raise"
 "yield" "async" "await" "global" "nonlocal" "assert" "del" "in" "is" "not"
 "and" "or" "match" "case"] @keyword
(string) @string
(integer) @number
(float) @number
(true) @constant
(false) @constant
(none) @constant
(comment) @comment
(function_definition name: (identifier) @function)
(class_definition name: (identifier) @type)
(call function: (identifier) @function)
(decorator (identifier) @function)
(attribute attribute: (identifier) @property)
"#
}

pub(crate) fn python_symbols() -> &'static str {
    r#"
(function_definition name: (identifier) @name.function)
(class_definition name: (identifier) @name.class)
(class_definition body: (block (function_definition name: (identifier) @name.method)))
(assignment left: (identifier) @name.variable)
"#
}

pub(crate) fn python_folding() -> &'static str {
    r#"
[(block) (list) (dictionary) (set)] @fold
"#
}

pub(crate) fn json_highlight() -> &'static str {
    r#"
(string) @string
(number) @number
(true) @constant
(false) @constant
(null) @constant
(pair key: (string) @property)
"#
}

pub(crate) fn json_symbols() -> &'static str {
    r#"
(pair key: (string) @name.other)
"#
}

pub(crate) fn json_folding() -> &'static str {
    r#"
[(object) (array)] @fold
"#
}

pub(crate) fn markdown_highlight() -> &'static str {
    r#"
(atx_heading (inline) @label)
(setext_heading (paragraph) @label)
(fenced_code_block) @string
(indented_code_block) @string
(link_title) @string
(link_destination) @property
(block_quote) @comment
"#
}

pub(crate) fn markdown_symbols() -> &'static str {
    r#"
(atx_heading (inline) @name.other)
(setext_heading (paragraph (inline) @name.other))
"#
}

pub(crate) fn markdown_folding() -> &'static str {
    r#"
[(list) (block_quote) (fenced_code_block)] @fold
"#
}

pub(crate) fn c_highlight() -> &'static str {
    r#"
["auto" "break" "case" "const" "continue" "default" "do" "else" "enum"
 "extern" "for" "goto" "if" "return" "sizeof" "static" "struct" "switch"
 "typedef" "union" "while" "inline" "restrict" "volatile" "signed"
 "unsigned"] @keyword
(primitive_type) @type
(type_identifier) @type
(sized_type_specifier) @type
(comment) @comment
(string_literal) @string
(char_literal) @string
(number_literal) @number
(true) @constant
(false) @constant
(null) @constant
(function_declarator declarator: (identifier) @function)
(call_expression function: (identifier) @function)
(field_expression field: (field_identifier) @property)
(statement_identifier) @label
"#
}

pub(crate) fn c_symbols() -> &'static str {
    r#"
(function_definition declarator: (function_declarator declarator: (identifier) @name.function))
(function_definition declarator: (function_declarator declarator: (pointer_declarator declarator: (identifier) @name.function)))
(struct_specifier name: (type_identifier) @name.struct)
(union_specifier name: (type_identifier) @name.struct)
(enum_specifier name: (type_identifier) @name.enum)
(type_definition declarator: (type_identifier) @name.type)
(enumerator name: (identifier) @name.constant)
"#
}

pub(crate) fn c_folding() -> &'static str {
    r#"
[(compound_statement) (field_declaration_list) (enumerator_list) (initializer_list)] @fold
"#
}

pub(crate) fn cpp_highlight() -> &'static str {
    r#"
["break" "case" "catch" "class" "const" "constexpr" "continue"
 "default" "delete" "do" "else" "enum" "explicit" "extern"
 "for" "friend" "if" "inline" "namespace" "new" "noexcept"
 "nullptr" "operator" "private" "protected" "public" "return" "sizeof"
 "static" "struct" "switch" "template" "throw" "try"
 "typedef" "typename" "union" "using" "virtual" "volatile" "while"]
@keyword
(this) @variable
(true) @constant
(false) @constant
(primitive_type) @type
(type_identifier) @type
(sized_type_specifier) @type
(auto) @type
(comment) @comment
(string_literal) @string
(raw_string_literal) @string
(char_literal) @string
(number_literal) @number
(function_declarator declarator: (identifier) @function)
(call_expression function: (identifier) @function)
(field_expression field: (field_identifier) @property)
(statement_identifier) @label
"#
}

pub(crate) fn cpp_symbols() -> &'static str {
    r#"
(function_definition declarator: (function_declarator declarator: (identifier) @name.function))
(function_definition declarator: (function_declarator declarator: (pointer_declarator declarator: (identifier) @name.function)))
(function_definition declarator: (function_declarator declarator: (qualified_identifier name: (identifier) @name.function)))
(class_specifier name: (type_identifier) @name.class)
(struct_specifier name: (type_identifier) @name.struct)
(union_specifier name: (type_identifier) @name.struct)
(enum_specifier name: (type_identifier) @name.enum)
(namespace_definition name: (namespace_identifier) @name.module)
(alias_declaration name: (type_identifier) @name.type)
(type_definition declarator: (type_identifier) @name.type)
(enumerator name: (identifier) @name.constant)
"#
}

pub(crate) fn cpp_folding() -> &'static str {
    r#"
[(compound_statement) (field_declaration_list) (enumerator_list) (initializer_list)] @fold
"#
}

pub(crate) fn go_highlight() -> &'static str {
    r#"
["break" "case" "chan" "const" "continue" "default" "defer" "else"
 "fallthrough" "for" "func" "go" "goto" "if" "import" "interface" "map"
 "package" "range" "return" "select" "struct" "switch" "type" "var"]
@keyword
(type_identifier) @type
(interpreted_string_literal) @string
(raw_string_literal) @string
(rune_literal) @string
(int_literal) @number
(float_literal) @number
(imaginary_literal) @number
(true) @constant
(false) @constant
(nil) @constant
(iota) @constant
(comment) @comment
(function_declaration name: (identifier) @function)
(method_declaration name: (field_identifier) @function)
(call_expression function: (identifier) @function)
(selector_expression field: (field_identifier) @property)
"#
}

pub(crate) fn go_symbols() -> &'static str {
    r#"
(function_declaration name: (identifier) @name.function)
(method_declaration name: (field_identifier) @name.method)
(type_declaration (type_spec name: (type_identifier) @name.type))
"#
}

pub(crate) fn go_folding() -> &'static str {
    r#"
[(block) (struct_type) (interface_type) (composite_literal)] @fold
"#
}

pub(crate) fn html_highlight() -> &'static str {
    r#"
(tag_name) @type
(attribute_name) @property
(attribute_value) @string
(quoted_attribute_value) @string
(comment) @comment
(entity) @constant
(doctype) @keyword
"#
}

pub(crate) fn html_symbols() -> &'static str {
    r#"
(attribute (attribute_name) @name.other)
"#
}

pub(crate) fn html_folding() -> &'static str {
    r#"
[(element) (script_element) (style_element)] @fold
"#
}

pub(crate) fn css_highlight() -> &'static str {
    r#"
(property_name) @property
(tag_name) @type
(class_name) @label
(id_name) @label
(string_value) @string
(comment) @comment
(integer_value) @number
(float_value) @number
(color_value) @constant
(function_name) @function
(at_keyword) @keyword
(important) @keyword
"#
}

pub(crate) fn css_symbols() -> &'static str {
    r#"
(class_selector (class_name) @name.other)
(id_selector (id_name) @name.other)
"#
}

pub(crate) fn css_folding() -> &'static str {
    r#"
[(block) (keyframe_block_list)] @fold
"#
}

pub(crate) fn yaml_highlight() -> &'static str {
    r#"
(plain_scalar) @string
(block_mapping_pair key: (_) @property)
(flow_pair key: (_) @property)
(comment) @comment
(double_quote_scalar) @string
(single_quote_scalar) @string
(block_scalar) @string
(integer_scalar) @number
(float_scalar) @number
(boolean_scalar) @constant
(null_scalar) @constant
(anchor_name) @label
(alias_name) @variable
(tag) @type
"#
}

pub(crate) fn yaml_symbols() -> &'static str {
    r#"
(block_mapping_pair key: (_) @name.other)
(flow_pair key: (_) @name.other)
"#
}

pub(crate) fn yaml_folding() -> &'static str {
    r#"
[(block_mapping) (block_sequence) (flow_mapping) (flow_sequence)] @fold
"#
}

pub(crate) fn toml_highlight() -> &'static str {
    r#"
(bare_key) @property
(quoted_key) @property
(string) @string
(integer) @number
(float) @number
(boolean) @constant
(comment) @comment
(local_date) @constant
(local_time) @constant
(local_date_time) @constant
(offset_date_time) @constant
"#
}

pub(crate) fn toml_symbols() -> &'static str {
    r#"
(pair (bare_key) @name.other)
(pair (quoted_key) @name.other)
(table (bare_key) @name.module)
"#
}

pub(crate) fn toml_folding() -> &'static str {
    r#"
[(array) (inline_table)] @fold
"#
}

pub(crate) fn bash_highlight() -> &'static str {
    r#"
["if" "then" "else" "elif" "fi" "for" "while" "do" "done" "case"
 "esac" "function" "in" "select" "until" "local" "export" "declare"
 "readonly" "unset"] @keyword
(comment) @comment
(string) @string
(raw_string) @string
(ansi_c_string) @string
(heredoc_body) @string
(number) @number
(variable_name) @variable
(special_variable_name) @variable
(function_definition name: (word) @function)
(command_name (word) @function)
"#
}

pub(crate) fn bash_symbols() -> &'static str {
    r#"
(function_definition name: (word) @name.function)
(variable_assignment name: (variable_name) @name.variable)
"#
}

pub(crate) fn bash_folding() -> &'static str {
    r#"
[(compound_statement) (subshell)] @fold
"#
}

pub(crate) fn sql_highlight() -> &'static str {
    r#"
[(keyword_select) (keyword_from) (keyword_where) (keyword_insert)
 (keyword_into) (keyword_update) (keyword_delete) (keyword_create)
 (keyword_table) (keyword_join) (keyword_left) (keyword_inner)
 (keyword_outer) (keyword_full) (keyword_cross) (keyword_on)
 (keyword_group) (keyword_order) (keyword_by) (keyword_limit)
 (keyword_offset) (keyword_values) (keyword_set) (keyword_as)
 (keyword_primary) (keyword_foreign) (keyword_begin) (keyword_commit)
 (keyword_rollback) (keyword_transaction) (keyword_alter) (keyword_drop)
 (keyword_and) (keyword_or) (keyword_not) (keyword_in) (keyword_is)
 (keyword_like) (keyword_between) (keyword_case) (keyword_when)
 (keyword_then) (keyword_else) (keyword_end) (keyword_cast)
 (keyword_distinct) (keyword_all) (keyword_union) (keyword_except)
 (keyword_intersect)] @keyword
(comment) @comment
(marginalia) @comment
(literal) @string
(keyword_true) @constant
(keyword_false) @constant
(keyword_null) @constant
(object_reference name: (identifier) @type)
(invocation (object_reference name: (identifier) @function))
(field name: (identifier) @property)
"#
}

pub(crate) fn sql_symbols() -> &'static str {
    r#"
(object_reference name: (identifier) @name.other)
"#
}

pub(crate) fn sql_folding() -> &'static str {
    r#"
[(subquery)] @fold
"#
}

pub(crate) fn php_highlight() -> &'static str {
    r#"
["abstract" "and" "as" "break" "case" "catch" "class" "clone" "const"
 "continue" "declare" "default" "do" "echo" "else" "elseif" "enddeclare"
 "endfor" "endforeach" "endif" "endswitch" "endwhile" "enum" "extends"
 "final" "finally" "fn" "for" "foreach" "function" "global" "goto" "if"
 "implements" "include" "include_once" "instanceof" "interface" "match"
 "namespace" "new" "or" "parent" "print" "private" "protected" "public"
 "readonly" "require" "require_once" "return" "self" "static" "switch"
 "throw" "trait" "try" "unset" "use" "while" "xor" "yield"] @keyword
(primitive_type) @type
(name) @type
(string) @string
(encapsed_string) @string
(heredoc) @string
(nowdoc) @string
(integer) @number
(float) @number
(boolean) @constant
(null) @constant
(comment) @comment
(variable_name) @variable
(function_definition name: (name) @function)
(method_declaration name: (name) @function)
(function_call_expression function: (name) @function)
(class_declaration name: (name) @type)
(const_element (name) @constant)
"#
}

pub(crate) fn php_symbols() -> &'static str {
    r#"
(function_definition name: (name) @name.function)
(method_declaration name: (name) @name.method)
(class_declaration name: (name) @name.class)
(interface_declaration name: (name) @name.interface)
(trait_declaration name: (name) @name.trait)
(enum_declaration name: (name) @name.enum)
(namespace_definition name: (namespace_name) @name.module)
(const_element (name) @name.constant)
"#
}

pub(crate) fn php_folding() -> &'static str {
    r#"
[(compound_statement) (declaration_list) (switch_block)] @fold
"#
}

pub(crate) fn java_highlight() -> &'static str {
    r#"
["abstract" "assert" "break" "case" "catch" "class" "continue" "default"
 "do" "else" "enum" "exports" "extends" "final" "finally" "for" "if"
 "implements" "import" "instanceof" "interface" "module" "native" "new"
 "open" "opens" "package" "permits" "private" "protected" "provides"
 "public" "record" "requires" "return" "sealed" "static" "strictfp"
 "switch" "synchronized" "throw" "throws" "to" "transient"
 "transitive" "try" "uses" "volatile" "while" "with" "yield"] @keyword
(integral_type) @type
(floating_point_type) @type
(boolean_type) @type
(void_type) @type
(type_identifier) @type
(string_literal) @string
(character_literal) @string
(decimal_integer_literal) @number
(hex_integer_literal) @number
(octal_integer_literal) @number
(binary_integer_literal) @number
(decimal_floating_point_literal) @number
(hex_floating_point_literal) @number
(true) @constant
(false) @constant
(null_literal) @constant
(line_comment) @comment
(block_comment) @comment
(method_declaration name: (identifier) @function)
(constructor_declaration name: (identifier) @function)
(method_invocation name: (identifier) @function)
(field_access field: (identifier) @property)
"#
}

pub(crate) fn java_symbols() -> &'static str {
    r#"
(method_declaration name: (identifier) @name.method)
(constructor_declaration name: (identifier) @name.method)
(class_declaration name: (identifier) @name.class)
(interface_declaration name: (identifier) @name.interface)
(enum_declaration name: (identifier) @name.enum)
(record_declaration name: (identifier) @name.class)
(annotation_type_declaration name: (identifier) @name.interface)
(variable_declarator name: (identifier) @name.variable)
(enum_constant name: (identifier) @name.constant)
"#
}

pub(crate) fn java_folding() -> &'static str {
    r#"
[(block) (class_body) (interface_body) (enum_body) (array_initializer)] @fold
"#
}

pub(crate) fn csharp_highlight() -> &'static str {
    r#"
["abstract" "as" "async" "await" "base" "break" "case" "catch" "checked"
 "class" "const" "continue" "default" "delegate" "do" "else" "enum"
 "event" "explicit" "extern" "false" "finally" "fixed" "for" "foreach"
 "get" "global" "goto" "if" "in" "init" "interface" "internal" "is" "lock"
 "namespace" "new" "operator" "out" "override" "params" "partial"
 "private" "property" "protected" "public" "readonly" "record" "ref"
 "restore" "return" "sealed" "set" "sizeof" "stackalloc" "static"
 "struct" "switch" "this" "throw" "true" "try" "typeof" "unchecked"
 "unsafe" "using" "var" "virtual" "volatile" "when" "while" "yield"]
@keyword
(predefined_type) @type
(string_literal) @string
(verbatim_string_literal) @string
(raw_string_literal) @string
(interpolated_string_expression) @string
(character_literal) @string
(integer_literal) @number
(real_literal) @number
(boolean_literal) @constant
(null_literal) @constant
(comment) @comment
(method_declaration name: (identifier) @function)
(constructor_declaration name: (identifier) @function)
(local_function_statement name: (identifier) @function)
(invocation_expression function: (identifier) @function)
(member_access_expression name: (identifier) @property)
"#
}

pub(crate) fn csharp_symbols() -> &'static str {
    r#"
(class_declaration name: (identifier) @name.class)
(interface_declaration name: (identifier) @name.interface)
(struct_declaration name: (identifier) @name.struct)
(record_declaration name: (identifier) @name.class)
(enum_declaration name: (identifier) @name.enum)
(method_declaration name: (identifier) @name.method)
(constructor_declaration name: (identifier) @name.method)
(local_function_statement name: (identifier) @name.function)
(namespace_declaration name: (_) @name.module)
(property_declaration name: (identifier) @name.variable)
"#
}

pub(crate) fn csharp_folding() -> &'static str {
    r#"
[(block) (declaration_list) (initializer_expression) (switch_body)] @fold
"#
}

pub(crate) fn lua_highlight() -> &'static str {
    r#"
["and" "do" "else" "elseif" "end" "for" "function" "goto" "if" "in"
 "local" "not" "or" "repeat" "return" "then" "until" "while"] @keyword
(string) @string
(number) @number
(true) @constant
(false) @constant
(nil) @constant
(comment) @comment
(function_declaration name: (identifier) @function)
(function_call name: (identifier) @function)
(method_index_expression method: (identifier) @function)
"#
}

pub(crate) fn lua_symbols() -> &'static str {
    r#"
(function_declaration name: (identifier) @name.function)
(variable_declaration (variable_list (identifier) @name.variable))
"#
}

pub(crate) fn lua_folding() -> &'static str {
    r#"
[(block) (table_constructor)] @fold
"#
}

pub(crate) fn groovy_highlight() -> &'static str {
    r#"
["abstract" "as" "assert" "break" "case" "catch" "class" "continue"
 "def" "default" "do" "else" "enum" "extends" "final" "finally" "for"
 "if" "implements" "import" "in" "instanceof" "interface" "new"
 "package" "private" "protected" "public" "return" "static"
 "switch" "throw" "throws" "try" "while" "yield"] @keyword
(integral_type) @type
(floating_point_type) @type
(boolean_type) @type
(void_type) @type
(type_identifier) @type
(string_literal) @string
(character_literal) @string
(decimal_integer_literal) @number
(hex_integer_literal) @number
(octal_integer_literal) @number
(binary_integer_literal) @number
(decimal_floating_point_literal) @number
(hex_floating_point_literal) @number
(true) @constant
(false) @constant
(null_literal) @constant
(line_comment) @comment
(block_comment) @comment
(method_declaration name: (identifier) @function)
(function_definition name: (identifier) @function)
(method_invocation name: (identifier) @function)
(field_access field: (identifier) @property)
"#
}

pub(crate) fn groovy_symbols() -> &'static str {
    r#"
(method_declaration name: (identifier) @name.method)
(function_definition name: (identifier) @name.function)
(class_declaration name: (identifier) @name.class)
(interface_declaration name: (identifier) @name.interface)
(enum_declaration name: (identifier) @name.enum)
(variable_declarator name: (identifier) @name.variable)
"#
}

pub(crate) fn groovy_folding() -> &'static str {
    r#"
[(block) (class_body) (closure)] @fold
"#
}

pub(crate) fn powershell_highlight() -> &'static str {
    r#"
["begin" "break" "catch" "continue" "data" "do" "dynamicparam" "else"
 "elseif" "end" "exit" "filter" "finally" "for" "foreach" "function"
 "if" "in" "inlinescript" "parallel" "param" "process" "return"
 "sequence" "switch" "throw" "trap" "try" "until" "while" "workflow"]
@keyword
(comment) @comment
(string_literal) @string
(expandable_string_literal) @string
(integer_literal) @number
(decimal_integer_literal) @number
(hexadecimal_integer_literal) @number
(real_literal) @number
(variable) @variable
(braced_variable) @variable
(function_name) @function
(command_name) @function
(type_name) @type
(type_identifier) @type
(generic_type_name) @type
"#
}

pub(crate) fn powershell_symbols() -> &'static str {
    r#"
(function_name) @name.function
"#
}

pub(crate) fn powershell_folding() -> &'static str {
    r#"
[(script_block) (statement_block) (hash_literal_body) (switch_body)] @fold
"#
}

pub(crate) fn ini_highlight() -> &'static str {
    r#"
(section_name (text) @label)
(setting_name) @property
(setting_value) @string
(comment) @comment
"#
}

pub(crate) fn ini_symbols() -> &'static str {
    r#"
(section_name (text) @name.module)
(setting_name) @name.other
"#
}

pub(crate) fn ini_folding() -> &'static str {
    r#"
(section) @fold
"#
}
