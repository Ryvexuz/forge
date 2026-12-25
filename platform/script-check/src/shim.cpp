// A small C interface over Luau's type checker. Everything here runs on one thread, apart from
// `script_check_cancel`. No exception leaves it.
//
// Answers are bytes: numbers as u32 in the order of this computer, texts as their length and their
// UTF-8. src/raw.rs reads them.

#include "Luau/Autocomplete.h"
#include "Luau/AstQuery.h"
#include "Luau/BuiltinDefinitions.h"
#include "Luau/Common.h"
#include "Luau/ExperimentalFlags.h"
#include "Luau/Frontend.h"
#include "Luau/Normalize.h"
#include "Luau/Subtyping.h"
#include "Luau/UnifierSharedState.h"
#include "Luau/Lexer.h"
#include "Luau/Parser.h"
#include "Luau/ToString.h"
#include "Luau/TypeUtils.h"

#include <cstdint>
#include <cstring>
#include <map>
#include <set>
#include <string>
#include <tuple>
#include <vector>

LUAU_FASTINT(LuauTypeInferIterationLimit)
LUAU_FASTINT(LuauTypeInferRecursionLimit)

using namespace Luau;

namespace
{

// What `forge.d.luau` is called among the modules. No file can have this name.
const std::string DEFINITIONS = "@forge";

// The flags of the type checker, without those of the parser and the interpreter: these have to
// be as in the copy of Luau that runs the scripts, or a script would be right here and not there.
const char* const ANALYSIS_FLAGS[] = {
#include "analysis_flags.inc"
    nullptr,
};

void setFlags()
{
    static const bool once = []
    {
        for (FValue<bool>* flag = FValue<bool>::list; flag; flag = flag->next)
            for (const char* const* name = ANALYSIS_FLAGS; *name; ++name)
                if (strcmp(*name, flag->name) == 0 && !isAnalysisFlagExperimental(flag->name))
                    flag->value = true;
        return true;
    }();
    (void)once;
}

struct Out
{
    std::string bytes;

    void number(size_t value)
    {
        uint32_t small = uint32_t(value);
        bytes.append(reinterpret_cast<const char*>(&small), sizeof small);
    }

    void text(std::string_view value)
    {
        number(value.size());
        bytes.append(value.data(), value.size());
    }

    void range(const Location& at)
    {
        number(at.begin.line);
        number(at.begin.column);
        number(at.end.line);
        number(at.end.column);
    }
};

// Where a name is made. `module` is empty if nobody knows.
struct Where
{
    std::string module;
    Location at;

    bool operator==(const Where& other) const
    {
        return module == other.module && at.begin == other.at.begin;
    }
};

enum class NameKind
{
    Local,
    Global,
    // After a dot or colon.
    Index,
    // In a table: `{ name = 1 }`.
    Key,
    // In the type of a table: `{ name: number }`.
    Field,
    Type,
    // The path in `require("path")`.
    Module,
};

// One place in a script where a name stands.
struct Name
{
    NameKind kind;
    Location at;
    std::string_view text;
    // Whether this is where it gets a value or meaning.
    bool makes = false;
    AstLocal* local = nullptr;
    AstExpr* expr = nullptr;
    AstExprTable* table = nullptr;
    AstTypeReference* type = nullptr;
};

struct NameCollector : AstVisitor
{
    std::vector<Name> names;

    Name& add(NameKind kind, const Location& at, const AstName& text)
    {
        names.push_back({kind, at, text.value ? std::string_view(text.value) : std::string_view()});
        return names.back();
    }

    void makesLocal(AstLocal* local)
    {
        if (!local)
            return;
        Name& name = add(NameKind::Local, local->location, local->name);
        name.local = local;
        name.makes = true;
    }

    void assigned(AstExpr* target)
    {
        if (AstExprGlobal* global = target->as<AstExprGlobal>())
        {
            Name& name = add(NameKind::Global, global->location, global->name);
            name.expr = global;
            name.makes = true;
        }
        else
            target->visit(this);
    }

    bool visit(AstType*) override
    {
        return true;
    }

    bool visit(AstTypePack*) override
    {
        return true;
    }

    bool visit(AstStatLocal* stat) override
    {
        for (AstLocal* local : stat->vars)
            makesLocal(local);
        return true;
    }

    bool visit(AstStatLocalFunction* stat) override
    {
        makesLocal(stat->name);
        return true;
    }

    bool visit(AstStatFunction* stat) override
    {
        assigned(stat->name);
        stat->func->visit(this);
        return false;
    }

    bool visit(AstStatAssign* stat) override
    {
        for (AstExpr* target : stat->vars)
            assigned(target);
        for (AstExpr* value : stat->values)
            value->visit(this);
        return false;
    }

    bool visit(AstExprFunction* function) override
    {
        for (AstLocal* local : function->args)
            makesLocal(local);
        return true;
    }

    bool visit(AstStatFor* stat) override
    {
        makesLocal(stat->var);
        return true;
    }

    bool visit(AstStatForIn* stat) override
    {
        for (AstLocal* local : stat->vars)
            makesLocal(local);
        return true;
    }

    bool visit(AstExprLocal* expr) override
    {
        Name& name = add(NameKind::Local, expr->location, expr->local->name);
        name.local = expr->local;
        name.expr = expr;
        return true;
    }

    bool visit(AstExprGlobal* expr) override
    {
        add(NameKind::Global, expr->location, expr->name).expr = expr;
        return true;
    }

    bool visit(AstExprIndexName* expr) override
    {
        expr->expr->visit(this);
        add(NameKind::Index, expr->indexLocation, expr->index).expr = expr;
        return false;
    }

    bool visit(AstExprTable* table) override
    {
        for (const AstExprTable::Item& item : table->items)
        {
            if (item.kind == AstExprTable::Item::Kind::Record)
            {
                AstExprConstantString* key = item.key->as<AstExprConstantString>();
                if (key)
                {
                    names.push_back({NameKind::Key, key->location, std::string_view(key->value.data, key->value.size)});
                    names.back().table = table;
                    names.back().expr = item.value;
                }
            }
            else if (item.key)
                item.key->visit(this);
            item.value->visit(this);
        }
        return false;
    }

    bool visit(AstExprCall* call) override
    {
        AstExprGlobal* global = call->func->as<AstExprGlobal>();
        if (global && global->name == "require" && call->args.size == 1)
            if (AstExprConstantString* path = call->args.data[0]->as<AstExprConstantString>())
            {
                names.push_back({NameKind::Module, path->location, std::string_view(path->value.data, path->value.size)});
                names.back().expr = path;
            }
        return true;
    }

    bool visit(AstTypeReference* type) override
    {
        if (type->prefixLocal && type->prefixLocation)
            add(NameKind::Local, *type->prefixLocation, *type->prefix).local = type->prefixLocal;
        add(NameKind::Type, type->nameLocation, type->name).type = type;
        return true;
    }

    bool visit(AstTypeTable* type) override
    {
        for (const AstTableProp& prop : type->props)
            add(NameKind::Field, prop.location, prop.name).makes = true;
        return true;
    }

    bool visit(AstStatTypeAlias* stat) override
    {
        add(NameKind::Type, stat->nameLocation, stat->name).makes = true;
        return true;
    }

    bool visit(AstStatTypeFunction* stat) override
    {
        add(NameKind::Type, stat->nameLocation, stat->name).makes = true;
        return true;
    }
};

std::vector<Name> namesOf(AstStatBlock* root)
{
    NameCollector collector;
    root->visit(&collector);
    std::stable_sort(
        collector.names.begin(),
        collector.names.end(),
        [](const Name& a, const Name& b)
        {
            return a.at.begin < b.at.begin;
        }
    );
    return std::move(collector.names);
}

// The name that starts, ends or goes on at a place. Of two that touch, the later one.
const Name* nameAt(const std::vector<Name>& names, Position place)
{
    const Name* found = nullptr;
    for (const Name& name : names)
        if (name.at.begin <= place && place <= name.at.end)
            found = &name;
    return found;
}

// What an expression is called in the head of a function, such as `world.find`.
std::string called(AstExpr* expr)
{
    if (AstExprLocal* local = expr->as<AstExprLocal>())
        return local->local->name.value;
    if (AstExprGlobal* global = expr->as<AstExprGlobal>())
        return global->name.value;
    if (AstExprIndexName* index = expr->as<AstExprIndexName>())
    {
        std::string of = called(index->expr);
        return (of.empty() ? of : of + index->op) + index->index.value;
    }
    return "";
}

extern "C" using Put = void (*)(void* to, const char* text, size_t size);
extern "C" using Resolve = void (*)(const char* from, size_t fromSize, const char* path, size_t pathSize, void* to, Put put);

extern "C" void script_check_put_string(void* to, const char* text, size_t size)
{
    static_cast<std::string*>(to)->assign(text, size);
}

struct Checker;

struct Files : FileResolver, ConfigResolver
{
    std::map<std::string, std::string> scripts;
    // By folder, with a slash at the end. The project folder is "".
    std::map<std::string, std::string> settings;
    struct Folder
    {
        Config config;
        // What its settings say. `config` has the strict way instead of the other one.
        Mode mode;
    };
    mutable std::map<std::string, Folder> configs;
    Resolve resolve = nullptr;

    std::optional<SourceCode> readSource(const ModuleName& name) override
    {
        auto found = scripts.find(name);
        if (found == scripts.end())
            return std::nullopt;
        return SourceCode{asStrict(found->second), SourceCode::Module};
    }

    // Luau has two ways to look at a script. The strict one takes everything that it cannot prove
    // for a mistake, and the other one hardly finds any. So all scripts are checked in the strict
    // way, and `Checker::isCertain` says which of the mistakes a script without types is told.
    static std::string asStrict(const std::string& text)
    {
        size_t at = findNonstrict(text);
        std::string strict = text;
        if (at != std::string::npos)
            strict.replace(at, 12, "--!strict   ");
        return strict;
    }

    // Where `--!nonstrict` is among the comments that the script begins with.
    static size_t findNonstrict(std::string_view text)
    {
        size_t at = 0;
        while (true)
        {
            at = text.find_first_not_of(" \t\r\n", at);
            if (at == std::string_view::npos || text.substr(at, 2) != "--" || text.substr(at, 4) == "--[[")
                return std::string::npos;
            if (text.substr(at, 12) == "--!nonstrict")
                return at;
            at = text.find('\n', at);
        }
    }

    std::string find(const std::string& from, std::string_view path) const
    {
        std::string to;
        resolve(from.data(), from.size(), path.data(), path.size(), &to, script_check_put_string);
        return to;
    }

    std::optional<ModuleInfo> resolveModule(const ModuleInfo* context, AstExpr* expr, const TypeCheckLimits&) override
    {
        AstExprConstantString* path = expr->as<AstExprConstantString>();
        if (!path || !context)
            return std::nullopt;
        std::string found = find(context->name, std::string_view(path->value.data, path->value.size));
        if (found.empty())
            return std::nullopt;
        return ModuleInfo{std::move(found)};
    }

    const Config& getConfig(const ModuleName& name, const TypeCheckLimits&) const override
    {
        return folderOf(name).config;
    }

    const Folder& folderOf(const std::string& name) const
    {
        return folder(name.substr(0, name.rfind('/') == std::string::npos ? 0 : name.rfind('/') + 1));
    }

    // The settings of a folder: its own, on top of those of the folders it is in.
    const Folder& folder(const std::string& path) const
    {
        auto known = configs.find(path);
        if (known != configs.end())
            return known->second;
        Config config;
        if (path.empty())
        {
            // Matters of taste. A project can turn them on.
            config.enabledLint.disableWarning(LintWarning::Code_LocalShadow);
            config.enabledLint.disableWarning(LintWarning::Code_SameLineStatement);
        }
        else
        {
            size_t above = path.rfind('/', path.size() - 2);
            const Folder& parent = folder(path.substr(0, above == std::string::npos ? 0 : above + 1));
            config = parent.config;
            config.mode = parent.mode;
        }
        auto own = settings.find(path);
        if (own != settings.end())
            // What is wrong with it is said by `script_check_settings`.
            parseConfig(own->second, config);
        Mode mode = config.mode;
        if (mode == Mode::Nonstrict)
            config.mode = Mode::Strict;
        return configs.emplace(path, Folder{std::move(config), mode}).first->second;
    }
};

struct Checker
{
    Files files;
    Frontend frontend;
    SourceModule definitions;
    std::map<std::string, Location, std::less<>> known;
    std::set<std::string, std::less<>> hooks;
    std::shared_ptr<FrontendCancellationToken> token = std::make_shared<FrontendCancellationToken>();

    static FrontendOptions options()
    {
        FrontendOptions options;
        // Types under the cursor need them.
        options.retainFullTypeGraphs = true;
        options.runLintChecks = true;
        return options;
    }

    explicit Checker(Resolve resolve)
        : frontend(SolverMode::New, &files, &files, options())
    {
        files.resolve = resolve;
        token->cancelled = false;
    }

    // Loads the script API. Returns what is wrong with it, if anything.
    std::string start(std::string_view api, std::string_view removed, std::string_view hookNames)
    {
        GlobalTypes& globals = frontend.globals;
        unfreeze(globals.globalTypes);
        registerBuiltinGlobals(frontend, globals);
        forget(removed);
        LoadDefinitionFileResult loaded = frontend.loadDefinitionFile(globals, globals.globalScope, api, DEFINITIONS, false);
        freeze(globals.globalTypes);
        if (!loaded.success)
        {
            std::string problem = "the script API cannot be read";
            for (const ParseError& error : loaded.parseResult.errors)
                problem += "\n" + std::to_string(error.getLocation().begin.line + 1) + ": " + error.getMessage();
            if (loaded.module)
                for (const TypeError& error : loaded.module->errors)
                    problem += "\n" + std::to_string(error.location.begin.line + 1) + ": " + toString(error);
            return problem;
        }
        definitions = std::move(loaded.sourceModule);
        for (AstStat* stat : definitions.root->body)
        {
            if (AstStatDeclareGlobal* global = stat->as<AstStatDeclareGlobal>())
                known[global->name.value] = global->nameLocation;
            else if (AstStatDeclareFunction* function = stat->as<AstStatDeclareFunction>())
                known[function->name.value] = function->nameLocation;
            else if (AstStatDeclareExternType* type = stat->as<AstStatDeclareExternType>())
                known[std::string("type ") + type->name.value] = type->location;
            else if (AstStatTypeAlias* alias = stat->as<AstStatTypeAlias>())
                known[std::string("type ") + alias->name.value] = alias->nameLocation;
        }
        words(
            hookNames,
            [this](std::string_view hook)
            {
                hooks.emplace(hook);
                nameParameters(std::string(hook));
            }
        );
        frontend.prepareModuleScope = [this](const ModuleName& name, const ScopePtr&, bool)
        {
            if (SourceModule* source = frontend.getSourceModule(name))
                annotateHooks(*source);
        };
        return "";
    }

    // What a parameter of a hook is called as a type. Nobody can write it.
    static std::string parameterType(const std::string& hook, size_t at)
    {
        return hook + ":" + std::to_string(at);
    }

    void nameParameters(const std::string& hook)
    {
        GlobalTypes& globals = frontend.globals;
        AstName name = globals.globalNames.names->get(hook.c_str());
        auto binding = globals.globalScope->bindings.find(Symbol(name));
        if (!name.value || binding == globals.globalScope->bindings.end())
            return;
        const FunctionType* type = get<FunctionType>(follow(binding->second.typeId));
        if (!type)
            return;
        std::vector<TypeId> parameters = flatten(type->argTypes).first;
        for (size_t i = 0; i < parameters.size(); ++i)
            globals.globalScope->exportedTypeBindings[parameterType(hook, i)] = TypeFun{parameters[i]};
    }

    // Luau does not look at what a global is declared as when a script gives it a function, so the
    // parameters of hooks would be unknown. They get their types here, as if they had been written.
    void annotateHooks(SourceModule& source)
    {
        for (AstStat* stat : source.root->body)
        {
            AstStatFunction* function = stat->as<AstStatFunction>();
            AstExprGlobal* global = function ? function->name->as<AstExprGlobal>() : nullptr;
            if (!global || !hooks.count(std::string_view(global->name.value)))
                continue;
            // Away from the parameters, so that nobody finds it there.
            Location at(function->location.begin, function->location.begin);
            for (size_t i = 0; i < function->func->args.size; ++i)
            {
                AstLocal* local = function->func->args.data[i];
                std::string type = parameterType(global->name.value, i);
                if (local->annotation || !frontend.globals.globalScope->exportedTypeBindings.count(type))
                    continue;
                AstName name = source.names->getOrAdd(type.data(), type.size());
                local->annotation = source.allocator->alloc<AstTypeReference>(at, std::nullopt, name, std::nullopt, at);
            }
        }
    }

    template<typename Run>
    static void words(std::string_view list, Run run)
    {
        while (!list.empty())
        {
            size_t end = std::min(list.find(' '), list.size());
            if (end > 0)
                run(list.substr(0, end));
            list.remove_prefix(std::min(end + 1, list.size()));
        }
    }

    // Takes names of Luau out that scripts cannot use here, such as `os` or `math.randomseed`.
    void forget(std::string_view removed)
    {
        GlobalTypes& globals = frontend.globals;
        words(
            removed,
            [&](std::string_view name)
            {
                size_t dot = name.find('.');
                AstName global = globals.globalNames.names->get(std::string(name.substr(0, dot)).c_str());
                auto binding = globals.globalScope->bindings.find(Symbol(global));
                if (!global.value || binding == globals.globalScope->bindings.end())
                    return;
                if (dot == std::string_view::npos)
                    globals.globalScope->bindings.erase(binding);
                else if (TableType* table = getMutable<TableType>(follow(binding->second.typeId)))
                    table->props.erase(std::string(name.substr(dot + 1)));
            }
        );
    }

    // --- Files

    void dirtyAll()
    {
        for (const auto& [name, _] : files.scripts)
            frontend.markDirty(name);
    }

    // Those that ask for a module look again, also if it was not there before.
    void dirtyAround(const std::string& name)
    {
        std::vector<std::string> askers;
        for (const auto& [other, node] : frontend.sourceNodes)
            if (node->requireSet.contains(name))
                askers.push_back(other);
        for (const std::string& asker : askers)
            frontend.markDirty(asker);
        frontend.markDirty(name);
    }

    void set(std::string name, std::string_view text)
    {
        auto found = files.scripts.find(name);
        if (found == files.scripts.end())
        {
            files.scripts.emplace(name, text);
            dirtyAround(name);
        }
        else if (found->second != text)
        {
            found->second = text;
            frontend.markDirty(name);
        }
    }

    void remove(const std::string& name)
    {
        if (files.scripts.erase(name) == 0)
            return;
        dirtyAround(name);
        frontend.clearModules({name});
    }

    // --- Problems

    bool isHookName(const std::string& script, const Location& at) const
    {
        SourceModule* source = const_cast<Frontend&>(frontend).getSourceModule(script);
        if (!source)
            return false;
        for (AstStat* stat : source->root->body)
        {
            // `on_reload = start`
            if (AstStatAssign* assign = stat->as<AstStatAssign>())
                for (AstExpr* to : assign->vars)
                    if (AstExprGlobal* global = to->as<AstExprGlobal>())
                        if (global->location == at && hooks.count(std::string_view(global->name.value)))
                            return true;
            if (AstStatFunction* function = stat->as<AstStatFunction>())
                if (AstExprGlobal* global = function->name->as<AstExprGlobal>())
                    if ((function->location == at || function->func->location == at || global->location == at) &&
                        hooks.count(std::string_view(global->name.value)))
                        return true;
        }
        return false;
    }

    // Those at a place in `known` say an error again.
    void lints(Out& out, size_t& count, const std::string& name, const std::vector<LintWarning>& list, bool fatal, const std::set<std::string>& known)
    {
        for (const LintWarning& lint : list)
        {
            if (known.count(toString(lint.location)))
                continue;
            size_t severity = fatal ? 1 : 2;
            switch (lint.code)
            {
            case LintWarning::Code_BuiltinGlobalWrite:
            case LintWarning::Code_FunctionUnused:
                // This is how a script answers a hook.
                if (isHookName(name, lint.location))
                    continue;
                if (lint.code == LintWarning::Code_FunctionUnused)
                {
                    // Others call global functions by their names, such as the mind of a character. What
                    // looks like a hook and is none has a mistake in its name.
                    if (lint.text.rfind("Function 'on_", 0) != 0)
                        continue;
                    severity = 3;
                }
                break;
            case LintWarning::Code_LocalUnused:
            case LintWarning::Code_ImportUnused:
                severity = 3;
                break;
            default:
                break;
            }
            ++count;
            out.number(severity);
            out.range(lint.location);
            out.text(LintWarning::getName(lint.code));
            out.text(lint.text);
        }
    }

    // Whether the script wants to hear of everything that cannot be proved.
    bool isStrict(const std::string& name)
    {
        auto text = files.scripts.find(name);
        if (text == files.scripts.end() || Files::findNonstrict(text->second) != std::string::npos)
            return false;
        SourceModule* source = frontend.getSourceModule(name);
        // `source->mode` is how it was checked in the end.
        if (std::optional<Mode> written = source ? parseMode(source->hotcomments) : std::nullopt)
            return *written == Mode::Strict;
        return files.folderOf(name).mode == Mode::Strict;
    }

    // Types of the script API and of Luau itself. Those that Luau works out from a script can be
    // too narrow: after `local target = nil` it takes nothing but nil for right.
    static bool isKnown(TypeId type)
    {
        return follow(type)->persistent;
    }

    // Whether it is a part of the script API that has names in it.
    static bool isApi(TypeId type)
    {
        return isKnown(type) && (get<TableType>(follow(type)) || get<ExternType>(follow(type)));
    }

    // Whether a value of this type is never one of another kind.
    static bool isPlain(TypeId type)
    {
        type = follow(type);
        if (const PrimitiveType* primitive = get<PrimitiveType>(type))
            return primitive->type != PrimitiveType::NilType;
        return get<SingletonType>(type) || get<ExternType>(type) || get<FunctionType>(type);
    }

    // The type of an expression, if the script has nothing to do with it.
    static bool isKnown(const Module& module, AstExpr* expr)
    {
        const TypeId* type = module.astTypes.find(expr);
        return type && isKnown(*type);
    }

    static void propertyNames(TypeId type, std::vector<std::string>& names, int depth = 0)
    {
        type = follow(type);
        if (const TableType* table = get<TableType>(type))
        {
            for (const auto& [name, _] : table->props)
                names.push_back(name);
        }
        else if (const ExternType* ext = get<ExternType>(type))
        {
            for (const auto& [name, _] : ext->props)
                names.push_back(name);
            if (ext->parent && depth < 16)
                propertyNames(*ext->parent, names, depth + 1);
        }
    }

    // How many letters somebody got wrong: left out, added, changed or swapped.
    static size_t slips(std::string_view a, std::string_view b)
    {
        std::vector<std::vector<size_t>> cost(a.size() + 1, std::vector<size_t>(b.size() + 1));
        for (size_t i = 0; i <= a.size(); ++i)
            for (size_t j = 0; j <= b.size(); ++j)
            {
                if (i == 0 || j == 0)
                {
                    cost[i][j] = i + j;
                    continue;
                }
                cost[i][j] = std::min({cost[i - 1][j] + 1, cost[i][j - 1] + 1, cost[i - 1][j - 1] + (a[i - 1] != b[j - 1])});
                if (i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1])
                    cost[i][j] = std::min(cost[i][j], cost[i - 2][j - 2] + 1);
            }
        return cost[a.size()][b.size()];
    }

    static std::string didYouMean(std::string_view written, const std::vector<std::string>& names)
    {
        const std::string* best = nullptr;
        size_t least = written.size() < 4 ? 2 : 3;
        for (const std::string& name : names)
        {
            size_t wrong = name.size() < 64 && written.size() < 64 ? slips(written, name) : least;
            if (wrong < least)
            {
                least = wrong;
                best = &name;
            }
        }
        return best ? ". Did you mean `" + *best + "`?" : "";
    }

    // What is wrong, in fewer words than Luau, which lists the whole type of `world`.
    std::string words(const TypeError& error, const std::string& name)
    {
        TypeErrorToStringOptions how{&files};
        if (const UnknownSymbol* symbol = get_if<UnknownSymbol>(&error.data))
        {
            bool type = symbol->context == UnknownSymbol::Type;
            std::vector<std::string> names;
            for (const auto& [known, _] : known)
                if (type == (known.compare(0, 5, "type ") == 0))
                    names.push_back(type ? known.substr(5) : known);
            std::string what = type ? "There is no type `" : "Nothing is called `";
            std::string more = didYouMean(symbol->name, names);
            if (SourceModule* source = frontend.getSourceModule(name); source && source->root && !type)
                for (AstNode* node : findAstAncestryOfPosition(*source, error.location.begin))
                    if (AstStatAssign* assign = node->as<AstStatAssign>())
                        for (AstExpr* to : assign->vars)
                            if (to->location == error.location)
                                return "There is no variable `" + symbol->name + "` yet. `local " + symbol->name + "` makes one" + more;
            return what + symbol->name + "` here" + more;
        }
        TypeId table = nullptr;
        std::string key;
        if (const UnknownProperty* unknown = get_if<UnknownProperty>(&error.data))
            std::tie(table, key) = std::make_pair(unknown->table, unknown->key);
        else if (const CannotExtendTable* extend = get_if<CannotExtendTable>(&error.data))
            std::tie(table, key) = std::make_pair(extend->tableType, extend->prop);
        else if (const PropertyAccessViolation* access = get_if<PropertyAccessViolation>(&error.data))
            std::tie(table, key) = std::make_pair(access->table, access->key);
        if (!table || key.empty() || property(table, key))
            return toString(error, how);
        std::vector<std::string> names;
        propertyNames(table, names);
        if (names.empty())
            return toString(error, how);
        std::string of;
        if (SourceModule* source = frontend.getSourceModule(name); source && source->root)
            for (AstNode* node : findAstAncestryOfPosition(*source, error.location.begin))
                if (AstExprIndexName* index = node->as<AstExprIndexName>())
                    if (key == index->index.value)
                        of = called(index->expr);
        ToStringOptions brief;
        brief.maxTypeLength = 80;
        brief.hideTableKind = true;
        std::string kind = get<ExternType>(follow(table)) ? toString(table, brief) : "";
        if (of.empty())
            of = kind.empty() ? toString(table, brief) : kind;
        else if (!kind.empty())
            kind = " (" + kind + ")";
        return "`" + of + "`" + (of == kind ? "" : kind) + " has no `" + key + "`" + didYouMean(key, names);
    }

    // Whether the function of a script says itself what it wants at this place in a call.
    bool hasTypeFor(const Module& module, AstExprCall* call, const Location& at)
    {
        const TypeId* type = module.astTypes.find(call->func);
        const FunctionType* function = type ? get<FunctionType>(follow(*type)) : nullptr;
        if (!function || !function->definition || !function->definition->definitionModuleName)
            return false;
        SourceModule* source = frontend.getSourceModule(*function->definition->definitionModuleName);
        if (!source || !source->root)
            return false;
        AstExprFunction* made = nullptr;
        for (AstNode* node : findAstAncestryOfPosition(*source, function->definition->definitionLocation.begin))
            if (AstExprFunction* one = node->as<AstExprFunction>(); one && one->location == function->definition->definitionLocation)
                made = one;
        // `a:f(x)` calls `function T.f(self, x)`, and `a.f(a, x)` calls `function T:f(x)`.
        for (size_t i = 0; made && i < call->args.size; ++i)
            if (call->args.data[i]->location.encloses(at))
            {
                size_t to = i + (call->self ? 1 : 0) - (made->self ? 1 : 0);
                return to < made->args.size && made->args.data[to]->annotation;
            }
        return false;
    }

    // Whether something is wrong with certainty, also in a script that does not say its types.
    bool isCertain(const TypeError& error, const std::string& name)
    {
        if (const UnknownProperty* unknown = get_if<UnknownProperty>(&error.data))
            return isApi(unknown->table);
        if (const UnknownPropButFoundLikeProp* unknown = get_if<UnknownPropButFoundLikeProp>(&error.data))
            return isApi(unknown->table);
        if (const CannotExtendTable* table = get_if<CannotExtendTable>(&error.data))
            return isApi(table->tableType);
        if (const PropertyAccessViolation* access = get_if<PropertyAccessViolation>(&error.data))
            return isApi(access->table);
        if (const CannotCallNonFunction* call = get_if<CannotCallNonFunction>(&error.data))
            return isPlain(call->ty);

        const TypeMismatch* mismatch = get_if<TypeMismatch>(&error.data);
        if (mismatch || get_if<CountMismatch>(&error.data))
        {
            SourceModule* source = frontend.getSourceModule(name);
            ModulePtr module = frontend.moduleResolver.getModule(name);
            if (!source || !source->root || !module)
                return false;
            if (mismatch && (!isPlain(mismatch->givenType) || isNil(follow(mismatch->wantedType))))
                return false;
            bool known = !mismatch || isKnown(mismatch->wantedType);
            // What a script compares and stores is its own business. What it gives to the API, and
            // where it wrote a type itself, is not.
            std::vector<AstNode*> around = findAstAncestryOfPosition(*source, error.location.begin);
            for (auto node = around.rbegin(); node != around.rend(); ++node)
            {
                if (AstExprCall* call = (*node)->as<AstExprCall>())
                    return (known && isKnown(*module, call->func)) || (mismatch && hasTypeFor(*module, call, error.location));
                if ((*node)->is<AstExprFunction>() || (*node)->is<AstExprTable>())
                    return false;
                if (AstStatLocal* local = (*node)->as<AstStatLocal>())
                {
                    for (AstLocal* one : local->vars)
                        if (one->annotation)
                            return true;
                    return false;
                }
                if (AstStatAssign* assign = (*node)->as<AstStatAssign>())
                {
                    for (AstExpr* to : assign->vars)
                        if (AstExprIndexName* index = to->as<AstExprIndexName>())
                            if (const TypeId* of = module->astTypes.find(index->expr); known && of && isApi(*of))
                                return true;
                    return false;
                }
                if ((*node)->asStat())
                    return false;
            }
            return false;
        }

        // These are about what is written, and not about the types of values.
        return get_if<SyntaxError>(&error.data) || get_if<UnknownSymbol>(&error.data) || get_if<UnknownRequire>(&error.data) ||
               get_if<IllegalRequire>(&error.data) || get_if<ModuleHasCyclicDependency>(&error.data) ||
               get_if<DuplicateTypeDefinition>(&error.data) || get_if<DuplicateGenericParameter>(&error.data) ||
               get_if<IncorrectGenericParameterCount>(&error.data) || get_if<SwappedGenericTypeParameter>(&error.data) ||
               get_if<FunctionRequiresSelf>(&error.data) || get_if<FunctionDoesNotTakeSelf>(&error.data);
    }

    bool fits(const Module& module, TypeId given, TypeId wanted)
    {
        InternalErrorReporter reporter;
        UnifierSharedState state(&reporter);
        state.counters.recursionLimit = FInt::LuauTypeInferRecursionLimit;
        state.counters.iterationLimit = FInt::LuauTypeInferIterationLimit;
        TypeCheckLimits limits;
        TypeFunctionRuntime runtime{NotNull{&reporter}, NotNull{&limits}};
        TypeArena arena;
        NotNull<BuiltinTypes> builtins = frontend.builtinTypes;
        Normalizer normalizer{&arena, builtins, NotNull{&state}, SolverMode::New};
        Subtyping subtyping{builtins, NotNull{&arena}, NotNull{&normalizer}, NotNull{&runtime}, NotNull{&reporter}};
        return subtyping.isSubtype(given, wanted, NotNull{module.getModuleScope().get()}).isSubtype;
    }

    // Parameters of hooks that are written with a type that the engine does not hand over.
    void hookParameters(Out& out, size_t& count, const std::string& name)
    {
        SourceModule* source = frontend.getSourceModule(name);
        ModulePtr module = frontend.moduleResolver.getModule(name);
        if (!source || !source->root || !module || !module->hasModuleScope())
            return;
        for (AstStat* stat : source->root->body)
        {
            AstStatFunction* function = stat->as<AstStatFunction>();
            AstExprGlobal* global = function ? function->name->as<AstExprGlobal>() : nullptr;
            if (!global || !hooks.count(std::string_view(global->name.value)))
                continue;
            for (size_t i = 0; i < function->func->args.size; ++i)
            {
                AstLocal* local = function->func->args.data[i];
                const auto& types = frontend.globals.globalScope->exportedTypeBindings;
                auto given = types.find(parameterType(global->name.value, i));
                const TypeId* written = local->annotation ? module->astResolvedTypes.find(local->annotation) : nullptr;
                if (!written || given == types.end() || get<AnyType>(follow(given->second.type)) || fits(*module, given->second.type, *written))
                    continue;
                ++count;
                out.number(1);
                out.range(local->annotation->location);
                out.text("TypeError");
                out.text("`" + std::string(global->name.value) + "` gets " + toString(given->second.type) + " here, not " + toString(*written));
            }
        }
    }

    void problems(Out& out, const std::string& name)
    {
        out.text(name);
        std::optional<CheckResult> result = frontend.getCheckResult(name, false);
        Out list;
        size_t count = 0;
        if (result)
        {
            // Luau says some things twice.
            std::set<std::pair<std::string, std::string>> said;
            std::set<std::string> places;
            bool strict = isStrict(name);
            for (const TypeError& error : result->errors)
            {
                if (!strict && !isCertain(error, name))
                    continue;
                const SyntaxError* syntax = get_if<SyntaxError>(&error.data);
                std::string text = syntax ? syntax->message : words(error, name);
                if (!said.emplace(toString(error.location), text).second)
                    continue;
                places.insert(toString(error.location));
                ++count;
                list.number(syntax ? 0 : 1);
                list.range(error.location);
                list.text(syntax ? "SyntaxError" : "TypeError");
                list.text(text);
            }
            hookParameters(list, count, name);
            lints(list, count, name, result->lintResult.errors, true, places);
            lints(list, count, name, result->lintResult.warnings, false, places);
            if (!result->timeoutHits.empty())
            {
                ++count;
                list.number(2);
                list.range(Location());
                list.text("Timeout");
                list.text("Checking this script took too long, so some of it was not checked");
            }
        }
        out.number(count);
        out.bytes += list.bytes;
    }

    std::vector<std::string> dirty() const
    {
        std::vector<std::string> list;
        for (const auto& [name, _] : files.scripts)
            if (frontend.isDirty(name))
                list.push_back(name);
        return list;
    }

    void check(Out& out, const std::string& name, double seconds)
    {
        std::vector<std::string> before = dirty();
        token->cancelled = false;
        FrontendOptions how = options();
        how.moduleTimeLimitSec = seconds;
        how.cancellationToken = token;
        if (files.scripts.count(name))
            frontend.check(name, how);
        std::vector<std::string> done;
        for (std::string& script : before)
            if (!frontend.isDirty(script))
                done.push_back(std::move(script));
        out.number(done.size());
        for (const std::string& script : done)
            problems(out, script);
    }

    // --- Names

    struct Script
    {
        SourceModule* source = nullptr;
        ModulePtr module;

        explicit operator bool() const
        {
            return source && source->root && module;
        }
    };

    Script script(const std::string& name)
    {
        if (frontend.isDirty(name))
            return {};
        return {frontend.getSourceModule(name), frontend.moduleResolver.getModule(name)};
    }

    struct Found
    {
        const Property* prop;
        Where where;
    };

    static TypeId typeOf(const Property& prop)
    {
        return follow(prop.readTy ? *prop.readTy : *prop.writeTy);
    }

    static Where whereOf(const Property& prop, const std::string& module)
    {
        if (prop.location || prop.typeLocation)
            return {module, prop.location ? *prop.location : *prop.typeLocation};
        if (const FunctionType* function = get<FunctionType>(typeOf(prop)))
            if (function->definition && function->definition->definitionModuleName)
                return {*function->definition->definitionModuleName, function->definition->originalNameLocation};
        return {};
    }

    // What a name after a dot or colon is, by the type of what is before it.
    std::optional<Found> property(TypeId type, const std::string& name, int depth = 0)
    {
        type = follow(type);
        if (depth > 16)
            return std::nullopt;
        if (const MetatableType* meta = get<MetatableType>(type))
        {
            if (auto found = property(meta->table, name, depth + 1))
                return found;
            if (auto index = property(meta->metatable, "__index", depth + 1))
                return property(typeOf(*index->prop), name, depth + 1);
            return std::nullopt;
        }
        if (const TableType* table = get<TableType>(type))
        {
            auto found = table->props.find(name);
            if (found == table->props.end())
                return std::nullopt;
            return Found{&found->second, whereOf(found->second, table->definitionModuleName)};
        }
        if (const ExternType* ext = get<ExternType>(type))
        {
            auto found = ext->props.find(name);
            if (found != ext->props.end())
                return Found{&found->second, whereOf(found->second, ext->definitionModuleName)};
            return ext->parent ? property(*ext->parent, name, depth + 1) : std::nullopt;
        }
        if (const UnionType* any = get<UnionType>(type))
        {
            for (TypeId option : any->options)
                if (auto found = property(option, name, depth + 1))
                    return found;
            return std::nullopt;
        }
        if (const IntersectionType* all = get<IntersectionType>(type))
        {
            for (TypeId part : all->parts)
                if (auto found = property(part, name, depth + 1))
                    return found;
            return std::nullopt;
        }
        if (std::optional<TypeId> meta = getMetatable(type, frontend.builtinTypes))
            if (auto index = property(*meta, "__index", depth + 1))
                return property(typeOf(*index->prop), name, depth + 1);
        return std::nullopt;
    }

    std::optional<Found> propertyOf(const Script& in, const Name& name)
    {
        const TypeId* type = nullptr;
        if (name.kind == NameKind::Index)
            type = in.module->astTypes.find(name.expr->as<AstExprIndexName>()->expr);
        else if (name.kind == NameKind::Key)
        {
            type = in.module->astExpectedTypes.find(name.table);
            if (type)
                if (auto found = property(*type, std::string(name.text)))
                    return found;
            type = in.module->astTypes.find(name.table);
        }
        return type ? property(*type, std::string(name.text)) : std::nullopt;
    }

    // The place in its own script where a value without a place of its own is first set.
    static Where firstMade(const Script& in, const std::vector<Name>& names, const Name& name)
    {
        for (const Name& other : names)
            if (other.kind == name.kind && other.text == name.text && other.makes)
                return {in.source->name, other.at};
        return {};
    }

    std::optional<std::pair<TypeFun, std::string>> typeNamed(const Script& in, const Name& name)
    {
        ScopePtr scope = findScopeAtPosition(*in.module, name.at.begin);
        if (!scope)
            return std::nullopt;
        std::string text(name.text);
        if (name.type && name.type->prefix)
        {
            for (Scope* at = scope.get(); at; at = at->parent.get())
            {
                auto from = at->importedModules.find(name.type->prefix->value);
                if (from == at->importedModules.end())
                    continue;
                if (ModulePtr module = frontend.moduleResolver.getModule(from->second))
                {
                    auto type = module->exportedTypeBindings.find(text);
                    if (type != module->exportedTypeBindings.end())
                        return std::make_pair(type->second, from->second);
                }
            }
            return std::nullopt;
        }
        for (Scope* at = scope.get(); at; at = at->parent.get())
            for (auto* bindings : {&at->privateTypeBindings, &at->exportedTypeBindings})
            {
                auto type = bindings->find(text);
                if (type != bindings->end())
                    return std::make_pair(type->second, at->parent ? in.source->name : DEFINITIONS);
            }
        return std::nullopt;
    }

    // The name of a type in its declaration, of which the checker keeps only the whole.
    Where typePlace(const std::string& module, const std::string& name)
    {
        if (module == DEFINITIONS)
        {
            auto at = known.find("type " + name);
            return at == known.end() ? Where() : Where{DEFINITIONS, at->second};
        }
        if (Script in = script(module))
            for (AstStat* stat : in.source->root->body)
            {
                if (AstStatTypeAlias* alias = stat->as<AstStatTypeAlias>(); alias && alias->name == name.c_str())
                    return {module, alias->nameLocation};
                if (AstStatTypeFunction* function = stat->as<AstStatTypeFunction>(); function && function->name == name.c_str())
                    return {module, function->nameLocation};
            }
        return {};
    }

    Where whereMade(const Script& in, const std::vector<Name>& names, const Name& name)
    {
        switch (name.kind)
        {
        case NameKind::Local:
            return {in.source->name, name.local->location};
        case NameKind::Global:
        {
            auto api = known.find(name.text);
            if (api != known.end())
                return {DEFINITIONS, api->second};
            return firstMade(in, names, name);
        }
        case NameKind::Index:
        case NameKind::Key:
        {
            if (auto found = propertyOf(in, name))
            {
                if (!found->where.module.empty())
                    return found->where;
                // Set by a line such as `t.x = 1`, which the checker does not note.
                return firstSet(in, names, name);
            }
            return {};
        }
        case NameKind::Field:
            return {in.source->name, name.at};
        case NameKind::Type:
            if (name.makes)
                return {in.source->name, name.at};
            if (auto type = typeNamed(in, name))
                return typePlace(type->second, std::string(name.text));
            return {};
        case NameKind::Module:
        {
            std::string found = files.find(in.source->name, name.text);
            if (files.scripts.count(found))
                return {found, Location()};
            return {};
        }
        }
        return {};
    }

    static Where firstSet(const Script& in, const std::vector<Name>& names, const Name& name)
    {
        for (const Name& other : names)
            if ((other.kind == NameKind::Index || other.kind == NameKind::Key) && other.text == name.text)
                return {in.source->name, other.at};
        return {};
    }

    std::optional<TypeId> typeAt(const Script& in, const Name& name)
    {
        if (name.kind == NameKind::Key || name.kind == NameKind::Index)
            if (const TypeId* type = in.module->astTypes.find(name.expr))
                return *type;
        if (name.kind == NameKind::Index || name.kind == NameKind::Key)
        {
            if (auto found = propertyOf(in, name))
                return typeOf(*found->prop);
            return std::nullopt;
        }
        if (name.expr)
            if (const TypeId* type = in.module->astTypes.find(name.expr))
                return *type;
        if (name.local)
            return bound(in, Symbol(name.local));
        if (name.kind == NameKind::Global)
        {
            AstName global = in.source->names->get(std::string(name.text).c_str());
            if (auto own = bound(in, Symbol(global)))
                return own;
            AstName api = frontend.globals.globalNames.names->get(std::string(name.text).c_str());
            return frontend.globals.globalScope->lookup(Symbol(api));
        }
        return std::nullopt;
    }

    static std::optional<TypeId> bound(const Script& in, Symbol symbol)
    {
        for (const auto& [_, scope] : in.module->scopes)
        {
            auto found = scope->bindings.find(symbol);
            if (found != scope->bindings.end())
                return found->second.typeId;
        }
        return std::nullopt;
    }

    void place(Out& out, const Where& where)
    {
        out.text(where.module);
        out.range(where.at);
    }

    static ToStringOptions wide()
    {
        ToStringOptions how;
        how.useLineBreaks = true;
        how.functionTypeArguments = true;
        how.hideTableKind = true;
        how.maxTypeLength = 1200;
        how.maxTableLength = 40;
        return how;
    }

    // A line such as `function world.find(name: string): Entity?`.
    std::string describe(const Script& in, const Name& name)
    {
        std::string text(name.text);
        if (name.kind == NameKind::Module)
            return "module " + files.find(in.source->name, name.text);
        ToStringOptions how = wide();
        if (name.kind == NameKind::Type)
        {
            std::optional<TypeFun> type;
            if (auto found = typeNamed(in, name))
                type = found->first;
            if (!type)
                return "type " + text;
            if (get<ExternType>(follow(type->type)))
                return "type " + text;
            how.ignoreSyntheticName = true;
            return "type " + text + " = " + toString(type->type, how);
        }
        if (name.kind == NameKind::Field)
            return "field " + text;
        std::optional<TypeId> type = typeAt(in, name);
        if (!type)
            return "";
        if (const FunctionType* function = get<FunctionType>(follow(*type)))
        {
            std::string head = name.kind == NameKind::Index ? called(name.expr) : text;
            how.hideFunctionSelfArgument = name.kind == NameKind::Index && name.expr->as<AstExprIndexName>()->op == ':';
            return "function " + toStringNamedFunction(head.empty() ? text : head, *function, how);
        }
        const char* what = name.kind == NameKind::Local ? "local " : name.kind == NameKind::Global ? "" : "field ";
        return what + text + ": " + toString(*type, how);
    }

    // Luau's own name for something of Luau or the script API, such as `@luau/global/math.floor`.
    std::string symbol(const Script& in, const Name& name)
    {
        if (name.kind == NameKind::Index)
            if (auto found = propertyOf(in, name))
                return found->prop->documentationSymbol.value_or("");
        if (name.kind == NameKind::Global)
            return "@luau/global/" + std::string(name.text);
        return "";
    }

    void hover(Out& out, const std::string& file, Position at)
    {
        Script in = script(file);
        if (!in)
            return;
        std::vector<Name> names = namesOf(in.source->root);
        const Name* name = nameAt(names, at);
        if (!name)
            return;
        std::string text = describe(in, *name);
        if (text.empty())
            return;
        out.range(name->at);
        out.text(text);
        out.text(symbol(in, *name));
        place(out, whereMade(in, names, *name));
    }

    void definition(Out& out, const std::string& file, Position at)
    {
        Script in = script(file);
        if (!in)
            return;
        std::vector<Name> names = namesOf(in.source->root);
        if (const Name* name = nameAt(names, at))
        {
            Where where = whereMade(in, names, *name);
            if (!where.module.empty())
                place(out, where);
        }
    }

    // The same thing under the same name, in one script or in all.
    std::vector<std::pair<std::string, Name>> usesOf(const std::string& file, Position at)
    {
        std::vector<std::pair<std::string, Name>> uses;
        Script in = script(file);
        if (!in)
            return uses;
        std::vector<Name> names = namesOf(in.source->root);
        const Name* name = nameAt(names, at);
        if (!name)
            return uses;
        Where target = whereMade(in, names, *name);
        if (target.module.empty())
            return uses;
        if (name->kind == NameKind::Local)
        {
            for (const Name& other : names)
                if (other.kind == NameKind::Local && other.local == name->local)
                    uses.emplace_back(file, other);
            return uses;
        }
        for (const auto& [script, _] : files.scripts)
        {
            Script other = this->script(script);
            if (!other)
                continue;
            std::vector<Name> all = script == file ? names : namesOf(other.source->root);
            for (const Name& use : all)
                if ((use.text == name->text || use.kind == NameKind::Module) && whereMade(other, all, use) == target)
                    uses.emplace_back(script, use);
        }
        return uses;
    }

    void uses(Out& out, const std::string& file, Position at)
    {
        auto list = usesOf(file, at);
        out.number(list.size());
        for (const auto& [script, name] : list)
        {
            out.text(script);
            out.range(name.at);
        }
    }

    // --- Renaming

    // For every name of a script, the number of the name that made it, so that two versions of a
    // script can be compared. Globals are compared by their text.
    static std::vector<std::pair<size_t, std::string_view>> structure(const std::vector<Name>& names)
    {
        std::map<const AstLocal*, size_t> made;
        std::vector<std::pair<size_t, std::string_view>> out;
        for (const Name& name : names)
        {
            if (name.kind == NameKind::Local)
                out.emplace_back(1 + made.emplace(name.local, made.size()).first->second, std::string_view());
            else
                out.emplace_back(0, name.kind == NameKind::Global ? name.text : std::string_view());
        }
        return out;
    }

    static bool isName(std::string_view text)
    {
        auto letter = [](char c)
        {
            return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || c == '_';
        };
        if (text.empty() || !letter(text[0]) || Lexer::isReserved(std::string(text)))
            return false;
        for (char c : text)
            if (!letter(c) && !(c >= '0' && c <= '9'))
                return false;
        return true;
    }

    // Writes why not, or nothing and the places to change.
    void rename(Out& out, const std::string& file, Position at, std::string_view to)
    {
        auto refuse = [&](std::string why)
        {
            out.text(why);
        };
        Script in = script(file);
        if (!in)
            return refuse("The script could not be read");
        std::vector<Name> names = namesOf(in.source->root);
        const Name* name = nameAt(names, at);
        if (!name)
            return refuse("There is no name here");
        bool own = name->kind == NameKind::Local || (name->kind == NameKind::Global && whereMade(in, names, *name).module == file);
        if (!own)
            return refuse("Only names that are made in this script can be renamed");
        if (!in.source->parseErrors.empty())
            return refuse("The script has to be free of syntax errors first");
        if (!isName(to))
            return refuse("`" + std::string(to) + "` cannot be a name");

        std::vector<Location> places;
        for (const Name& other : names)
            if (other.kind == name->kind && (name->kind == NameKind::Local ? other.local == name->local : other.text == name->text))
                if (places.empty() || !(places.back().begin == other.at.begin))
                    places.push_back(other.at);

        const std::string& text = files.scripts[file];
        std::string after;
        size_t copied = 0, line = 0, start = 0;
        for (const Location& place : places)
        {
            while (line < place.begin.line)
            {
                start = text.find('\n', start) + 1;
                ++line;
            }
            after.append(text, copied, start + place.begin.column - copied);
            after.append(to);
            copied = start + place.end.column;
        }
        after.append(text, copied, std::string::npos);

        Allocator allocator;
        AstNameTable table(allocator);
        ParseResult parsed = Parser::parse(after.data(), after.size(), table, allocator);
        bool same = parsed.errors.empty();
        if (same)
        {
            std::vector<Name> renamed = namesOf(parsed.root);
            auto was = structure(names), is = structure(renamed);
            same = was.size() == is.size();
            for (size_t i = 0; same && i < was.size(); ++i)
            {
                bool changed = name->kind == NameKind::Global && names[i].kind == NameKind::Global && names[i].text == name->text;
                same = was[i].first == is[i].first && (changed ? is[i].second == to : was[i].second == is[i].second);
                // A global of that name may be there already.
                if (!changed && name->kind == NameKind::Global && names[i].kind == NameKind::Global && names[i].text == to)
                    same = false;
            }
        }
        if (!same)
            return refuse("There is another `" + std::string(to) + "` that it would be mixed up with");
        refuse("");
        out.number(places.size());
        for (const Location& place : places)
            out.range(place);
    }

    // --- While typing

    void complete(Out& out, const std::string& file, Position at)
    {
        Script in = script(file);
        if (!in)
            return;
        AutocompleteResult result = autocomplete(
            frontend,
            file,
            at,
            [](std::string, std::optional<const ExternType*>, std::optional<std::string>) -> std::optional<AutocompleteEntryMap>
            {
                return std::nullopt;
            }
        );
        // Names after a dot can say where they come from.
        const TypeId* before = nullptr;
        if (!result.ancestry.empty())
            if (AstExprIndexName* index = result.ancestry.back()->as<AstExprIndexName>())
                before = in.module->astTypes.find(index->expr);
        out.number(size_t(result.context));
        // Parameters of hooks are no types that anybody can write.
        auto hidden = [](const AutocompleteEntry& entry, const std::string& name)
        {
            return entry.kind == AutocompleteEntryKind::Type && name.find(':') != std::string::npos;
        };
        size_t shown = 0;
        for (const auto& [text, entry] : result.entryMap)
            shown += !hidden(entry, text);
        out.number(shown);
        ToStringOptions how;
        how.functionTypeArguments = true;
        how.hideTableKind = true;
        how.maxTypeLength = 160;
        how.maxTableLength = 6;
        for (const auto& [text, entry] : result.entryMap)
        {
            if (hidden(entry, text))
                continue;
            const FunctionType* function = entry.type ? get<FunctionType>(follow(*entry.type)) : nullptr;
            out.text(text);
            out.number(size_t(entry.kind));
            out.number(
                (function ? 1 : 0) | (entry.deprecated ? 2 : 0) | (entry.typeCorrect != TypeCorrectKind::None ? 4 : 0) |
                (entry.wrongIndexType ? 8 : 0) | (entry.parens == ParenthesesRecommendation::CursorAfter ? 16 : 0) |
                (entry.parens == ParenthesesRecommendation::CursorInside ? 32 : 0) | (entry.replaceDotWithColon ? 64 : 0)
            );
            out.text(entry.insertText.value_or(""));
            if (function && entry.kind != AutocompleteEntryKind::GeneratedFunction)
            {
                how.hideFunctionSelfArgument = entry.indexedWithSelf;
                out.text(toStringNamedFunction(text, *function, how));
            }
            else
                out.text(entry.type ? toString(*entry.type, how) : "");
            out.text(entry.documentationSymbol.value_or(""));
            Where where;
            if (before)
            {
                if (auto found = property(*before, text))
                    where = found->where;
            }
            else if (entry.kind == AutocompleteEntryKind::Type)
            {
                if (known.count("type " + text))
                    where = typePlace(DEFINITIONS, text);
            }
            else if (entry.prop && *entry.prop)
            {
                auto from = entry.containingExternType ? (*entry.containingExternType)->definitionModuleName : std::string();
                where = whereOf(**entry.prop, from);
            }
            else if (auto api = known.find(text); api != known.end() && entry.kind == AutocompleteEntryKind::Binding)
                where = {DEFINITIONS, api->second};
            else if (function && function->definition && function->definition->definitionModuleName)
                where = {*function->definition->definitionModuleName, function->definition->originalNameLocation};
            place(out, where);
        }
    }

    // The parenthesis of the call that a place is in, and how many commas are between.
    std::optional<std::pair<Position, size_t>> openCall(const std::string& text, Position at)
    {
        Allocator allocator;
        AstNameTable table(allocator);
        Lexer lexer(text.data(), text.size(), table);
        lexer.setSkipComments(true);
        struct Open
        {
            Position at;
            size_t commas;
            bool call;
        };
        std::vector<Open> open;
        bool callable = false, head = false;
        while (true)
        {
            const Lexeme& next = lexer.next();
            if (next.type == Lexeme::Eof || next.location.begin >= at)
                break;
            switch (int(next.type))
            {
            case '(':
                open.push_back({next.location.begin, 0, callable});
                break;
            case '{':
            case '[':
            case Lexeme::InterpStringBegin:
                open.push_back({next.location.begin, 0, false});
                break;
            case ')':
            case '}':
            case ']':
            case Lexeme::InterpStringEnd:
                if (!open.empty())
                    open.pop_back();
                break;
            case ',':
                if (!open.empty())
                    ++open.back().commas;
                break;
            default:
                break;
            }
            // In `function name(`, the parenthesis is no call.
            if (next.type == Lexeme::ReservedFunction)
                head = true;
            callable = !head && (next.type == Lexeme::Name || int(next.type) == ')' || int(next.type) == ']');
            if (int(next.type) == '(')
                head = false;
        }
        if (open.empty() || !open.back().call)
            return std::nullopt;
        return std::make_pair(open.back().at, open.back().commas);
    }

    struct FindCall : AstVisitor
    {
        Position parenthesis;
        Position at;
        AstExprCall* found = nullptr;
        // Whether the place is in the body of a function that is an argument of the call.
        bool inside = false;

        FindCall(Position parenthesis, Position at)
            : parenthesis(parenthesis)
            , at(at)
        {
        }

        bool visit(AstExprFunction* function) override
        {
            const Location& body = function->body->location;
            inside |= body.begin > parenthesis && body.begin <= at && at <= body.end;
            return true;
        }

        bool visit(AstExprCall* call) override
        {
            // The one whose function ends last before the parenthesis.
            if (call->func->location.end <= parenthesis && call->location.end > parenthesis)
                if (!found || call->func->location.end >= found->func->location.end)
                    found = call;
            return true;
        }
    };

    void oneSignature(Out& out, const std::string& head, const FunctionType& function, bool skipSelf)
    {
        ToStringOptions how;
        how.functionTypeArguments = true;
        how.hideTableKind = true;
        how.maxTypeLength = 300;
        auto [params, tail] = flatten(function.argTypes);
        std::string text = head + "(";
        std::vector<std::pair<size_t, size_t>> parts;
        for (size_t i = skipSelf ? 1 : 0; i < params.size(); ++i)
        {
            if (!parts.empty())
                text += ", ";
            size_t start = text.size();
            if (i < function.argNames.size() && function.argNames[i])
                text += function.argNames[i]->name + ": ";
            text += toString(params[i], how);
            parts.emplace_back(start, text.size());
        }
        bool more = false;
        if (tail)
            if (const VariadicTypePack* rest = get<VariadicTypePack>(follow(*tail)); !rest || !rest->hidden)
            {
                if (!parts.empty())
                    text += ", ";
                size_t start = text.size();
                text += "...";
                if (rest)
                    text += ": " + toString(rest->ty, how);
                parts.emplace_back(start, text.size());
                more = true;
            }
        text += "): " + (size(function.retTypes) == 0 && finite(function.retTypes) ? "()" : toString(function.retTypes, how));
        out.text(text);
        out.number(more);
        out.number(parts.size());
        for (auto [start, end] : parts)
        {
            out.number(start);
            out.number(end);
        }
    }

    void signature(Out& out, const std::string& file, Position at)
    {
        Script in = script(file);
        if (!in)
            return;
        auto open = openCall(files.scripts[file], at);
        if (!open)
            return;
        FindCall finder(open->first, at);
        in.source->root->visit(&finder);
        AstExprCall* call = finder.found;
        if (!call || finder.inside)
            return;
        const TypeId* type = in.module->astOriginalCallTypes.find(call);
        if (!type)
            type = in.module->astTypes.find(call->func);
        if (!type)
            return;
        std::vector<const FunctionType*> list;
        TypeId followed = follow(*type);
        if (const UnionType* any = get<UnionType>(followed))
            for (TypeId option : any->options)
                if (get<FunctionType>(follow(option)))
                    followed = follow(option);
        if (const FunctionType* function = get<FunctionType>(followed))
            list.push_back(function);
        else if (const IntersectionType* all = get<IntersectionType>(followed))
            for (TypeId part : all->parts)
                if (const FunctionType* function = get<FunctionType>(follow(part)))
                    list.push_back(function);
        if (list.empty())
            return;
        std::vector<Name> names = namesOf(in.source->root);
        Where where;
        std::string luau;
        if (const Name* name = nameAt(names, call->func->location.end))
        {
            where = whereMade(in, names, *name);
            luau = symbol(in, *name);
        }
        out.number(open->second);
        out.text(luau);
        place(out, where);
        out.number(list.size());
        std::string head = called(call->func);
        for (const FunctionType* function : list)
            oneSignature(out, head, *function, call->self);
    }
};

// Runs something and writes 1 and its answer, or 0 and what went wrong.
template<typename Run>
void safely(void* to, Put put, Run run)
{
    Out answer;
    try
    {
        Out out;
        run(out);
        answer.number(1);
        answer.bytes += out.bytes;
    }
    catch (const std::exception& error)
    {
        answer.bytes.clear();
        answer.number(0);
        answer.text(error.what());
    }
    catch (...)
    {
        answer.bytes.clear();
        answer.number(0);
        answer.text("unknown error");
    }
    put(to, answer.bytes.data(), answer.bytes.size());
}

} // namespace

struct Text
{
    const char* data;
    size_t size;

    operator std::string_view() const
    {
        return size ? std::string_view(data, size) : std::string_view();
    }

    operator std::string() const
    {
        return size ? std::string(data, size) : std::string();
    }
};

extern "C"
{

void* script_check_new(Text api, Text removed, Text hooks, Resolve resolve, void* to, Put put)
{
    Checker* checker = nullptr;
    safely(
        to,
        put,
        [&](Out& out)
        {
            setFlags();
            auto made = std::make_unique<Checker>(resolve);
            std::string problem = made->start(api, removed, hooks);
            if (!problem.empty())
                throw std::runtime_error(problem);
            checker = made.release();
        }
    );
    return checker;
}

void script_check_free(void* checker)
{
    delete static_cast<Checker*>(checker);
}

// What this returns stops the check that is running, from any thread, for as long as it is kept.
void* script_check_token(void* checker)
{
    return new std::shared_ptr<FrontendCancellationToken>(static_cast<Checker*>(checker)->token);
}

void script_check_cancel(void* token)
{
    (*static_cast<std::shared_ptr<FrontendCancellationToken>*>(token))->cancel();
}

void script_check_token_free(void* token)
{
    delete static_cast<std::shared_ptr<FrontendCancellationToken>*>(token);
}

// kind: 0 a script, 1 the settings of a folder. `there` is false once the file is gone.
void script_check_file(void* checker, uint32_t kind, Text name, Text text, bool there, void* to, Put put)
{
    safely(
        to,
        put,
        [&](Out& out)
        {
            Checker& c = *static_cast<Checker*>(checker);
            std::string path = name;
            if (kind == 0)
                return there ? c.set(path, text) : c.remove(path);
            c.files.configs.clear();
            if (there)
                c.files.settings[path] = text;
            else
                c.files.settings.erase(path);
            c.dirtyAll();
            Config config;
            if (std::optional<std::string> problem = there ? parseConfig(text, config) : std::nullopt)
                out.text(*problem);
        }
    );
}

void script_check_dirty(void* checker, void* to, Put put)
{
    safely(
        to,
        put,
        [&](Out& out)
        {
            std::vector<std::string> list = static_cast<Checker*>(checker)->dirty();
            out.number(list.size());
            for (const std::string& name : list)
                out.text(name);
        }
    );
}

void script_check_run(void* checker, Text name, double seconds, void* to, Put put)
{
    safely(
        to,
        put,
        [&](Out& out)
        {
            static_cast<Checker*>(checker)->check(out, name, seconds);
        }
    );
}

void script_check_ask(void* checker, uint32_t question, Text name, uint32_t line, uint32_t column, Text more, void* to, Put put)
{
    safely(
        to,
        put,
        [&](Out& out)
        {
            Checker& c = *static_cast<Checker*>(checker);
            std::string file = name;
            Position at{line, column};
            switch (question)
            {
            case 0:
                return c.complete(out, file, at);
            case 1:
                return c.hover(out, file, at);
            case 2:
                return c.signature(out, file, at);
            case 3:
                return c.definition(out, file, at);
            case 4:
                return c.uses(out, file, at);
            case 5:
                return c.rename(out, file, at, more);
            }
        }
    );
}

// Every global name that scripts can use, for a test.
void script_check_globals(void* checker, void* to, Put put)
{
    safely(
        to,
        put,
        [&](Out& out)
        {
            const Scope& scope = *static_cast<Checker*>(checker)->frontend.globals.globalScope;
            std::set<std::string> names;
            for (const auto& [symbol, binding] : scope.bindings)
            {
                names.insert(symbol.c_str());
                if (const TableType* table = get<TableType>(follow(binding.typeId)))
                    for (const auto& [prop, _] : table->props)
                        names.insert(std::string(symbol.c_str()) + "." + prop);
            }
            out.number(names.size());
            for (const std::string& name : names)
                out.text(name);
        }
    );
}
}
