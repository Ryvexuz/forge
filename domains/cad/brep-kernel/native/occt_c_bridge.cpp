// Thin, exception-safe C ABI bridge over OpenCASCADE Technology (OCCT 8.0.2).
// Every extern "C" function catches Standard_Failure, std::exception, and (...)
// into a thread-local error buffer so zero C++ exceptions unwind across FFI.

#include <Bnd_Box.hxx>
#include <BRepAdaptor_Curve.hxx>
#include <BRepAlgoAPI_Common.hxx>
#include <BRepAlgoAPI_Cut.hxx>
#include <BRepAlgoAPI_Fuse.hxx>
#include <BRepBndLib.hxx>
#include <BRepCheck_Analyzer.hxx>
#include <BRepFilletAPI_MakeChamfer.hxx>
#include <BRepFilletAPI_MakeFillet.hxx>
#include <BRepGProp.hxx>
#include <BRepLib.hxx>
#include <BRepMesh_IncrementalMesh.hxx>
#include <BRepPrimAPI_MakeBox.hxx>
#include <BRepPrimAPI_MakeCylinder.hxx>
#include <BRepPrimAPI_MakeSphere.hxx>
#include <BRepTools.hxx>
#include <BRep_Tool.hxx>
#include <DESTEP_Parameters.hxx>
#include <GProp_GProps.hxx>
#include <IFSelect_ReturnStatus.hxx>
#include <IMeshTools_Parameters.hxx>
#include <Interface_Static.hxx>
#include <Message.hxx>
#include <Message_Gravity.hxx>
#include <Message_Messenger.hxx>
#include <Message_Printer.hxx>
#include <NCollection_IndexedMap.hxx>
#include <NCollection_List.hxx>
#include <NCollection_Sequence.hxx>
#include <OSD.hxx>
#include <Poly_Triangulation.hxx>
#include <Precision.hxx>
#include <STEPControl_Controller.hxx>
#include <STEPControl_Reader.hxx>
#include <STEPControl_StepModelType.hxx>
#include <STEPControl_Writer.hxx>
#include <Standard_Failure.hxx>
#include <Standard_Version.hxx>
#include <TCollection_AsciiString.hxx>
#include <TopAbs_ShapeEnum.hxx>
#include <TopExp.hxx>
#include <TopExp_Explorer.hxx>
#include <TopLoc_Location.hxx>
#include <TopTools_ShapeMapHasher.hxx>
#include <TopoDS.hxx>
#include <TopoDS_Edge.hxx>
#include <TopoDS_Face.hxx>
#include <TopoDS_Shape.hxx>
#include <UnitsMethods_LengthUnit.hxx>
#include <gp_Ax2.hxx>
#include <gp_Dir.hxx>
#include <gp_Pnt.hxx>
#include <gp_Trsf.hxx>
#include <gp_Vec.hxx>

#include <algorithm>
#include <cctype>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <mutex>
#include <sstream>
#include <string>
#include <unordered_map>
#include <vector>

#if defined(_WIN32)
#define BSW_EXPORT extern "C" __declspec(dllexport)
#else
#define BSW_EXPORT extern "C" __attribute__((visibility("default")))
#endif

struct BswOcctShape {
  TopoDS_Shape shape;
};

struct BswOcctMesh {
  std::vector<double> vertices;   // 3 * num_vertices
  std::vector<double> normals;    // 3 * num_vertices
  std::vector<uint32_t> indices;  // 3 * num_triangles
  std::vector<uint32_t> face_ids; // num_triangles
  uint32_t face_count = 0;
};

struct BswOcctByteBuf {
  std::string data;
};

namespace {

thread_local std::string g_last_error;
thread_local std::string g_last_diag;

std::once_flag g_init_once;
int32_t g_init_status = -1;
std::string g_init_error;
std::mutex g_step_mutex;

void set_error(const std::string& msg) {
  g_last_error = msg;
}

void clear_error() {
  g_last_error.clear();
}

void append_diag(const std::string& msg) {
  constexpr size_t kMaxDiagBytes = 8192;
  if (g_last_diag.size() >= kMaxDiagBytes) {
    return;
  }
  if (!g_last_diag.empty()) {
    g_last_diag.push_back('\n');
  }
  const size_t avail = kMaxDiagBytes - g_last_diag.size();
  g_last_diag.append(msg.substr(0, avail));
}

class BswMessagePrinter final : public Message_Printer {
 public:
  BswMessagePrinter() {
    SetTraceLevel(Message_Warning);
  }

 protected:
  void send(const TCollection_AsciiString& theString,
            const Message_Gravity theGravity) const override {
    if (theGravity >= Message_Warning && !theString.IsEmpty()) {
      append_diag(theString.ToCString());
    }
  }
};

void set_process_env(const char* name, const std::string& value) {
#if defined(_WIN32)
  _putenv_s(name, value.c_str());
#else
  setenv(name, value.c_str(), 1);
#endif
}

template <typename Ret, typename Fn>
Ret ffi_guard(Ret err_val, Fn&& fn) noexcept {
  clear_error();
  try {
    return fn();
  } catch (const Standard_Failure& ex) {
    const char* etype = ex.ExceptionType() ? ex.ExceptionType() : "Standard_Failure";
    const char* msg = ex.what() ? ex.what() : "";
    set_error(std::string(etype) + ": " + msg);
    return err_val;
  } catch (const std::exception& ex) {
    const char* msg = ex.what() ? ex.what() : "";
    set_error(std::string("std::exception: ") + msg);
    return err_val;
  } catch (...) {
    set_error("unknown C++ exception in OCCT bridge");
    return err_val;
  }
}

std::string join_path(const std::string& base, const char* child) {
  if (base.empty()) {
    return std::string(child);
  }
  const char last = base.back();
  if (last == '/' || last == '\\') {
    return base + child;
  }
#if defined(_WIN32)
  return base + "\\" + child;
#else
  return base + "/" + child;
#endif
}

bool is_finite_pos(double v) {
  return std::isfinite(v) && v > 0.0;
}

bool is_finite_vec3(double x, double y, double z) {
  return std::isfinite(x) && std::isfinite(y) && std::isfinite(z);
}

std::string upper_ascii(const char* s) {
  if (!s) {
    return "";
  }
  std::string out(s);
  for (char& ch : out) {
    ch = static_cast<char>(std::toupper(static_cast<unsigned char>(ch)));
  }
  return out;
}

bool check_closed_solid_shape(const TopoDS_Shape& shape, std::string& reason) {
  if (shape.IsNull()) {
    reason = "shape is null";
    return false;
  }
  TopExp_Explorer solid_ex(shape, TopAbs_SOLID);
  if (!solid_ex.More()) {
    reason = "shape contains no solid";
    return false;
  }
  TopExp_Explorer free_face_ex(shape, TopAbs_FACE, TopAbs_SOLID);
  if (free_face_ex.More()) {
    reason = "shape contains faces outside any solid";
    return false;
  }
  for (TopExp_Explorer sh_ex(shape, TopAbs_SHELL); sh_ex.More(); sh_ex.Next()) {
    if (!BRep_Tool::IsClosed(sh_ex.Current())) {
      reason = "shape contains an open shell";
      return false;
    }
  }
  BRepCheck_Analyzer analyzer(shape);
  if (!analyzer.IsValid()) {
    reason = "BRepCheck_Analyzer::IsValid() returned false";
    return false;
  }
  return true;
}

template <typename Algo>
BswOcctShape* run_boolean_op(const BswOcctShape* a,
                             const BswOcctShape* b,
                             int32_t run_parallel,
                             const char* op_name) {
  if (!a || !b || a->shape.IsNull() || b->shape.IsNull()) {
    set_error(std::string(op_name) + ": null input shape");
    return nullptr;
  }
  Algo op;
  NCollection_List<TopoDS_Shape> args;
  NCollection_List<TopoDS_Shape> tools;
  args.Append(a->shape);
  tools.Append(b->shape);
  op.SetArguments(args);
  op.SetTools(tools);
  op.SetRunParallel(run_parallel != 0);
  op.SetNonDestructive(true);
  op.Build();

  if (!op.IsDone() || op.HasErrors() || op.Shape().IsNull()) {
    std::ostringstream oss;
    oss << op_name << " failed";
    if (op.HasErrors()) {
      oss << ": ";
      op.DumpErrors(oss);
    }
    set_error(oss.str());
    return nullptr;
  }
  TopoDS_Shape res = op.Shape();
  BRepCheck_Analyzer analyzer(res);
  if (!analyzer.IsValid()) {
    set_error(std::string(op_name) + " produced invalid B-rep per BRepCheck_Analyzer");
    return nullptr;
  }
  return new BswOcctShape{res};
}

bool find_edge_by_midpoint(const TopoDS_Shape& shape,
                           double mx,
                           double my,
                           double mz,
                           double tol,
                           TopoDS_Edge& out_edge) {
  if (!is_finite_vec3(mx, my, mz) || !is_finite_pos(tol)) {
    set_error("invalid midpoint or tolerance");
    return false;
  }
  NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> edge_map;
  TopExp::MapShapes(shape, TopAbs_EDGE, edge_map);

  const gp_Pnt target(mx, my, mz);
  double best_dist = tol;
  bool found = false;
  int match_count = 0;

  for (int i = 1; i <= edge_map.Extent(); ++i) {
    const TopoDS_Edge& edge = TopoDS::Edge(edge_map(i));
    if (BRep_Tool::Degenerated(edge)) {
      continue;
    }
    BRepAdaptor_Curve curve(edge);
    const double u0 = curve.FirstParameter();
    const double u1 = curve.LastParameter();
    if (!std::isfinite(u0) || !std::isfinite(u1)) {
      continue;
    }
    const gp_Pnt mid = curve.Value(0.5 * (u0 + u1));
    const double d = mid.Distance(target);
    if (d <= tol) {
      ++match_count;
      if (!found || d < best_dist) {
        best_dist = d;
        out_edge = edge;
        found = true;
      }
    }
  }

  if (!found) {
    set_error("no edge midpoint matched within tolerance");
    return false;
  }
  if (match_count > 1) {
    set_error("ambiguous midpoint matched multiple edges within tolerance");
    return false;
  }
  return true;
}

struct CellKey {
  int64_t x;
  int64_t y;
  int64_t z;

  bool operator==(const CellKey& o) const noexcept {
    return x == o.x && y == o.y && z == o.z;
  }
};

struct CellKeyHash {
  size_t operator()(const CellKey& k) const noexcept {
    uint64_t h = static_cast<uint64_t>(k.x) * 73856093ULL;
    h ^= static_cast<uint64_t>(k.y) * 19349663ULL;
    h ^= static_cast<uint64_t>(k.z) * 83492791ULL;
    return static_cast<size_t>(h ^ (h >> 32));
  }
};

class VertexWelder {
 public:
  explicit VertexWelder(double tol)
      : tol_(std::max(tol, 1e-12)),
        tol_sq_(tol_ * tol_),
        inv_cell_(1.0 / std::max(tol_, 1e-9)) {}

  uint32_t insert(double x, double y, double z) {
    const int64_t cx = static_cast<int64_t>(std::llround(x * inv_cell_));
    const int64_t cy = static_cast<int64_t>(std::llround(y * inv_cell_));
    const int64_t cz = static_cast<int64_t>(std::llround(z * inv_cell_));

    for (int64_t dx = -1; dx <= 1; ++dx) {
      for (int64_t dy = -1; dy <= 1; ++dy) {
        for (int64_t dz = -1; dz <= 1; ++dz) {
          const auto it = grid_.find(CellKey{cx + dx, cy + dy, cz + dz});
          if (it == grid_.end()) {
            continue;
          }
          for (uint32_t idx : it->second) {
            const size_t base = static_cast<size_t>(idx) * 3;
            const double ddx = positions_[base] - x;
            const double ddy = positions_[base + 1] - y;
            const double ddz = positions_[base + 2] - z;
            if (ddx * ddx + ddy * ddy + ddz * ddz <= tol_sq_) {
              return idx;
            }
          }
        }
      }
    }

    const uint32_t new_idx = static_cast<uint32_t>(positions_.size() / 3);
    positions_.push_back(x);
    positions_.push_back(y);
    positions_.push_back(z);
    grid_[CellKey{cx, cy, cz}].push_back(new_idx);
    return new_idx;
  }

  std::vector<double>& positions() { return positions_; }

 private:
  double tol_;
  double tol_sq_;
  double inv_cell_;
  std::vector<double> positions_;
  std::unordered_map<CellKey, std::vector<uint32_t>, CellKeyHash> grid_;
};

}  // namespace

BSW_EXPORT int32_t bsw_occt_init(const char* resource_dir) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!resource_dir || resource_dir[0] == '\0') {
      set_error("bsw_occt_init: resource_dir must be non-empty");
      return -1;
    }
    const std::string res_str(resource_dir);
    std::call_once(g_init_once, [&]() {
      try {
        OSD::SetSignal(false);
        const occ::handle<Message_Messenger>& msgr = Message::DefaultMessenger();
        msgr->ChangePrinters().Clear();
        msgr->AddPrinter(new BswMessagePrinter());

        set_process_env("CSF_LANGUAGE", "us");
        set_process_env("CSF_SHMessage", join_path(res_str, "SHMessage"));
        set_process_env("CSF_XSMessage", join_path(res_str, "XSMessage"));
        set_process_env("CSF_TObjMessage", join_path(res_str, "TObj"));
        const std::string std_res = join_path(res_str, "StdResource");
        set_process_env("CSF_StandardDefaults", std_res);
        set_process_env("CSF_PluginDefaults", std_res);
        set_process_env("CSF_XCAFDefaults", std_res);
        set_process_env("CSF_TObjDefaults", std_res);
        set_process_env("CSF_StandardLiteDefaults", std_res);
        const std::string xstep_res = join_path(res_str, "XSTEPResource");
        set_process_env("CSF_STEPDefaults", xstep_res);
        set_process_env("CSF_IGESDefaults", xstep_res);
        set_process_env("CSF_XmlOcafResource", join_path(res_str, "XmlOcafResource"));
        set_process_env("CSF_MIGRATION_TYPES", join_path(std_res, "MigrationSheet.txt"));

        STEPControl_Controller::Init();
        Interface_Static::SetCVal("xstep.cascade.unit", "MM");
        Interface_Static::SetCVal("write.step.unit", "MM");
        Interface_Static::SetCVal("write.step.schema", "AP214IS");
        g_init_status = 0;
      } catch (const Standard_Failure& ex) {
        g_init_error = ex.what() ? ex.what() : "OCCT init Standard_Failure";
        g_init_status = -1;
      } catch (const std::exception& ex) {
        g_init_error = ex.what() ? ex.what() : "OCCT init std::exception";
        g_init_status = -1;
      } catch (...) {
        g_init_error = "OCCT init unknown exception";
        g_init_status = -1;
      }
    });
    if (g_init_status != 0) {
      set_error(g_init_error);
    }
    return g_init_status;
  });
}

BSW_EXPORT const char* bsw_occt_last_error() {
  return g_last_error.c_str();
}

BSW_EXPORT const char* bsw_occt_last_diagnostics() {
  return g_last_diag.c_str();
}

BSW_EXPORT void bsw_occt_clear_diagnostics() {
  g_last_diag.clear();
}

BSW_EXPORT const char* bsw_occt_version(int32_t* major, int32_t* minor, int32_t* maint) {
  if (major) {
    *major = OCC_VERSION_MAJOR;
  }
  if (minor) {
    *minor = OCC_VERSION_MINOR;
  }
  if (maint) {
    *maint = OCC_VERSION_MAINTENANCE;
  }
  return OCC_VERSION_COMPLETE;
}

BSW_EXPORT void bsw_occt_shape_free(BswOcctShape* s) {
  try {
    delete s;
  } catch (...) {
  }
}

BSW_EXPORT BswOcctShape* bsw_occt_shape_clone(const BswOcctShape* s) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_shape_clone: null shape");
      return nullptr;
    }
    return new BswOcctShape{s->shape};
  });
}

BSW_EXPORT int32_t bsw_occt_shape_is_valid(const BswOcctShape* s) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_shape_is_valid: null shape");
      return -1;
    }
    BRepCheck_Analyzer analyzer(s->shape);
    return analyzer.IsValid() ? 1 : 0;
  });
}

BSW_EXPORT int32_t bsw_occt_shape_counts(const BswOcctShape* s,
                                         uint32_t* solids,
                                         uint32_t* shells,
                                         uint32_t* faces,
                                         uint32_t* edges,
                                         uint32_t* vertices,
                                         int32_t* is_closed_solid) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_shape_counts: null shape");
      return -1;
    }
    auto count_kind = [&](TopAbs_ShapeEnum kind) -> uint32_t {
      NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> map;
      TopExp::MapShapes(s->shape, kind, map);
      return static_cast<uint32_t>(map.Extent());
    };
    if (solids) {
      *solids = count_kind(TopAbs_SOLID);
    }
    if (shells) {
      *shells = count_kind(TopAbs_SHELL);
    }
    if (faces) {
      *faces = count_kind(TopAbs_FACE);
    }
    if (edges) {
      *edges = count_kind(TopAbs_EDGE);
    }
    if (vertices) {
      *vertices = count_kind(TopAbs_VERTEX);
    }
    if (is_closed_solid) {
      std::string dummy;
      *is_closed_solid = check_closed_solid_shape(s->shape, dummy) ? 1 : 0;
    }
    return 0;
  });
}

BSW_EXPORT int32_t bsw_occt_shape_mass_props(const BswOcctShape* s,
                                             double* out_volume,
                                             double* out_area,
                                             double* out_bbox_6) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_shape_mass_props: null shape");
      return -1;
    }
    if (out_volume) {
      GProp_GProps vprops;
      BRepGProp::VolumeProperties(s->shape, vprops, 1e-7, false, true);
      const double vol = vprops.Mass();
      if (!std::isfinite(vol)) {
        set_error("non-finite volume computed");
        return -1;
      }
      *out_volume = vol;
    }
    if (out_area) {
      GProp_GProps sprops;
      BRepGProp::SurfaceProperties(s->shape, sprops, 1e-7, true);
      const double area = sprops.Mass();
      if (!std::isfinite(area)) {
        set_error("non-finite surface area computed");
        return -1;
      }
      *out_area = area;
    }
    if (out_bbox_6) {
      Bnd_Box box;
      BRepBndLib::AddOptimal(s->shape, box, false, false);
      if (box.IsVoid()) {
        set_error("void bounding box");
        return -1;
      }
      double xmin = 0.0, ymin = 0.0, zmin = 0.0;
      double xmax = 0.0, ymax = 0.0, zmax = 0.0;
      box.Get(xmin, ymin, zmin, xmax, ymax, zmax);
      if (!is_finite_vec3(xmin, ymin, zmin) || !is_finite_vec3(xmax, ymax, zmax)) {
        set_error("non-finite bounding box");
        return -1;
      }
      out_bbox_6[0] = xmin;
      out_bbox_6[1] = ymin;
      out_bbox_6[2] = zmin;
      out_bbox_6[3] = xmax;
      out_bbox_6[4] = ymax;
      out_bbox_6[5] = zmax;
    }
    return 0;
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_make_box(double dx, double dy, double dz) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!is_finite_pos(dx) || !is_finite_pos(dy) || !is_finite_pos(dz)) {
      set_error("bsw_occt_make_box: dimensions must be positive and finite");
      return nullptr;
    }
    BRepPrimAPI_MakeBox maker(dx, dy, dz);
    maker.Build();
    if (!maker.IsDone() || maker.Shape().IsNull()) {
      set_error("BRepPrimAPI_MakeBox failed");
      return nullptr;
    }
    return new BswOcctShape{maker.Shape()};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_make_box_at(double ox,
                                              double oy,
                                              double oz,
                                              double dx,
                                              double dy,
                                              double dz) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!is_finite_vec3(ox, oy, oz) || !is_finite_pos(dx) || !is_finite_pos(dy) ||
        !is_finite_pos(dz)) {
      set_error("bsw_occt_make_box_at: invalid origin or dimensions");
      return nullptr;
    }
    BRepPrimAPI_MakeBox maker(gp_Pnt(ox, oy, oz), dx, dy, dz);
    maker.Build();
    if (!maker.IsDone() || maker.Shape().IsNull()) {
      set_error("BRepPrimAPI_MakeBox failed");
      return nullptr;
    }
    return new BswOcctShape{maker.Shape()};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_make_cylinder(double ox,
                                                double oy,
                                                double oz,
                                                double ax,
                                                double ay,
                                                double az,
                                                double radius,
                                                double height) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!is_finite_vec3(ox, oy, oz) || !is_finite_vec3(ax, ay, az) ||
        !is_finite_pos(radius) || !is_finite_pos(height)) {
      set_error("bsw_occt_make_cylinder: invalid parameters");
      return nullptr;
    }
    const gp_Vec dir_vec(ax, ay, az);
    if (dir_vec.Magnitude() <= Precision::Confusion()) {
      set_error("bsw_occt_make_cylinder: axis vector has zero length");
      return nullptr;
    }
    const gp_Ax2 axes(gp_Pnt(ox, oy, oz), gp_Dir(dir_vec));
    BRepPrimAPI_MakeCylinder maker(axes, radius, height);
    maker.Build();
    if (!maker.IsDone() || maker.Shape().IsNull()) {
      set_error("BRepPrimAPI_MakeCylinder failed");
      return nullptr;
    }
    return new BswOcctShape{maker.Shape()};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_make_sphere(double cx,
                                              double cy,
                                              double cz,
                                              double radius) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!is_finite_vec3(cx, cy, cz) || !is_finite_pos(radius)) {
      set_error("bsw_occt_make_sphere: invalid center or radius");
      return nullptr;
    }
    BRepPrimAPI_MakeSphere maker(gp_Pnt(cx, cy, cz), radius);
    maker.Build();
    if (!maker.IsDone() || maker.Shape().IsNull()) {
      set_error("BRepPrimAPI_MakeSphere failed");
      return nullptr;
    }
    return new BswOcctShape{maker.Shape()};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_boolean_cut(const BswOcctShape* a,
                                              const BswOcctShape* b,
                                              int32_t run_parallel) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    return run_boolean_op<BRepAlgoAPI_Cut>(a, b, run_parallel, "BRepAlgoAPI_Cut");
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_boolean_fuse(const BswOcctShape* a,
                                               const BswOcctShape* b,
                                               int32_t run_parallel) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    return run_boolean_op<BRepAlgoAPI_Fuse>(a, b, run_parallel, "BRepAlgoAPI_Fuse");
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_boolean_common(const BswOcctShape* a,
                                                 const BswOcctShape* b,
                                                 int32_t run_parallel) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    return run_boolean_op<BRepAlgoAPI_Common>(a, b, run_parallel, "BRepAlgoAPI_Common");
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_fillet_all_edges(const BswOcctShape* s, double radius) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_fillet_all_edges: null shape");
      return nullptr;
    }
    if (!is_finite_pos(radius)) {
      set_error("bsw_occt_fillet_all_edges: radius must be positive and finite");
      return nullptr;
    }
    BRepFilletAPI_MakeFillet fillet(s->shape);
    NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> edge_map;
    TopExp::MapShapes(s->shape, TopAbs_EDGE, edge_map);
    int added = 0;
    for (int i = 1; i <= edge_map.Extent(); ++i) {
      const TopoDS_Edge& edge = TopoDS::Edge(edge_map(i));
      if (!BRep_Tool::Degenerated(edge)) {
        fillet.Add(radius, edge);
        ++added;
      }
    }
    if (added == 0) {
      set_error("bsw_occt_fillet_all_edges: shape has no non-degenerate edges");
      return nullptr;
    }
    fillet.Build();
    if (!fillet.IsDone() || fillet.Shape().IsNull()) {
      set_error("BRepFilletAPI_MakeFillet failed");
      return nullptr;
    }
    const TopoDS_Shape res = fillet.Shape();
    BRepCheck_Analyzer analyzer(res);
    if (!analyzer.IsValid()) {
      set_error("BRepFilletAPI_MakeFillet produced invalid shape per BRepCheck_Analyzer");
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_fillet_edge_by_midpoint(const BswOcctShape* s,
                                                          double mx,
                                                          double my,
                                                          double mz,
                                                          double tol,
                                                          double radius) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_fillet_edge_by_midpoint: null shape");
      return nullptr;
    }
    if (!is_finite_pos(radius)) {
      set_error("bsw_occt_fillet_edge_by_midpoint: radius must be positive and finite");
      return nullptr;
    }
    TopoDS_Edge edge;
    if (!find_edge_by_midpoint(s->shape, mx, my, mz, tol, edge)) {
      return nullptr;
    }
    BRepFilletAPI_MakeFillet fillet(s->shape);
    fillet.Add(radius, edge);
    fillet.Build();
    if (!fillet.IsDone() || fillet.Shape().IsNull()) {
      set_error("BRepFilletAPI_MakeFillet failed for selected edge");
      return nullptr;
    }
    const TopoDS_Shape res = fillet.Shape();
    BRepCheck_Analyzer analyzer(res);
    if (!analyzer.IsValid()) {
      set_error("BRepFilletAPI_MakeFillet produced invalid shape per BRepCheck_Analyzer");
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_chamfer_edge_by_midpoint(const BswOcctShape* s,
                                                           double mx,
                                                           double my,
                                                           double mz,
                                                           double tol,
                                                           double distance) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_chamfer_edge_by_midpoint: null shape");
      return nullptr;
    }
    if (!is_finite_pos(distance)) {
      set_error("bsw_occt_chamfer_edge_by_midpoint: distance must be positive and finite");
      return nullptr;
    }
    TopoDS_Edge edge;
    if (!find_edge_by_midpoint(s->shape, mx, my, mz, tol, edge)) {
      return nullptr;
    }
    BRepFilletAPI_MakeChamfer chamfer(s->shape);
    chamfer.Add(distance, edge);
    chamfer.Build();
    if (!chamfer.IsDone() || chamfer.Shape().IsNull()) {
      set_error("BRepFilletAPI_MakeChamfer failed for selected edge");
      return nullptr;
    }
    const TopoDS_Shape res = chamfer.Shape();
    BRepCheck_Analyzer analyzer(res);
    if (!analyzer.IsValid()) {
      set_error("BRepFilletAPI_MakeChamfer produced invalid shape per BRepCheck_Analyzer");
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctMesh* bsw_occt_tessellate(const BswOcctShape* s,
                                            double lin_deflection,
                                            double ang_deflection,
                                            int32_t run_parallel,
                                            double weld_tol) {
  return ffi_guard<BswOcctMesh*>(nullptr, [&]() -> BswOcctMesh* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_tessellate: null shape");
      return nullptr;
    }
    if (!is_finite_pos(lin_deflection) || !is_finite_pos(ang_deflection)) {
      set_error("bsw_occt_tessellate: deflections must be positive and finite");
      return nullptr;
    }
    if (!std::isfinite(weld_tol) || weld_tol <= 0.0) {
      weld_tol = Precision::Confusion();
    }

    TopoDS_Shape work_shape = s->shape;
    BRepTools::Clean(work_shape);

    IMeshTools_Parameters params;
    params.Deflection = lin_deflection;
    params.Angle = ang_deflection;
    params.InParallel = (run_parallel != 0);
    params.Relative = false;

    BRepMesh_IncrementalMesh mesher(work_shape, params);
    if (!mesher.IsDone()) {
      set_error("BRepMesh_IncrementalMesh failed");
      return nullptr;
    }
    BRepLib::EnsureNormalConsistency(work_shape, 0.001, true);

    NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> face_map;
    TopExp::MapShapes(work_shape, TopAbs_FACE, face_map);
    if (face_map.Extent() == 0) {
      set_error("bsw_occt_tessellate: shape contains zero faces");
      return nullptr;
    }

    VertexWelder welder(weld_tol);
    std::vector<uint32_t> raw_indices;
    std::vector<uint32_t> face_ids;
    std::vector<double> raw_normal_accum;

    for (int f_idx = 1; f_idx <= face_map.Extent(); ++f_idx) {
      const TopoDS_Face& face = TopoDS::Face(face_map(f_idx));
      TopLoc_Location loc;
      const occ::handle<Poly_Triangulation>& tri = BRep_Tool::Triangulation(face, loc);
      if (tri.IsNull() || tri->NbTriangles() <= 0 || tri->NbNodes() <= 0) {
        set_error("face triangulation is missing or empty");
        return nullptr;
      }

      const gp_Trsf trsf = loc.Transformation();
      const bool has_trsf = !loc.IsIdentity();
      bool reverse_winding = (face.Orientation() == TopAbs_REVERSED);
      if (has_trsf && trsf.IsNegative()) {
        reverse_winding = !reverse_winding;
      }

      const int nb_nodes = tri->NbNodes();
      std::vector<uint32_t> node_to_welded(static_cast<size_t>(nb_nodes), 0);
      std::vector<gp_Pnt> world_pts(static_cast<size_t>(nb_nodes));
      std::vector<gp_Vec> world_norms(static_cast<size_t>(nb_nodes));
      const bool has_normals = tri->HasNormals();

      for (int n = 1; n <= nb_nodes; ++n) {
        gp_Pnt p = tri->Node(n);
        if (has_trsf) {
          p.Transform(trsf);
        }
        if (!is_finite_vec3(p.X(), p.Y(), p.Z())) {
          set_error("non-finite tessellation vertex");
          return nullptr;
        }
        world_pts[static_cast<size_t>(n - 1)] = p;
        node_to_welded[static_cast<size_t>(n - 1)] = welder.insert(p.X(), p.Y(), p.Z());

        if (has_normals) {
          const gp_Dir nd = tri->Normal(n);
          gp_Vec nv(nd.X(), nd.Y(), nd.Z());
          if (has_trsf) {
            nv.Transform(trsf);
          }
          if (face.Orientation() == TopAbs_REVERSED) {
            nv.Reverse();
          }
          world_norms[static_cast<size_t>(n - 1)] = nv;
        }
      }

      if (raw_normal_accum.size() < welder.positions().size()) {
        raw_normal_accum.resize(welder.positions().size(), 0.0);
      }

      const int nb_tris = tri->NbTriangles();
      for (int t = 1; t <= nb_tris; ++t) {
        int n1 = 0, n2 = 0, n3 = 0;
        tri->Triangle(t).Get(n1, n2, n3);
        if (n1 < 1 || n1 > nb_nodes || n2 < 1 || n2 > nb_nodes || n3 < 1 || n3 > nb_nodes) {
          set_error("triangle node index out of range");
          return nullptr;
        }
        if (reverse_winding) {
          std::swap(n2, n3);
        }
        const uint32_t i1 = node_to_welded[static_cast<size_t>(n1 - 1)];
        const uint32_t i2 = node_to_welded[static_cast<size_t>(n2 - 1)];
        const uint32_t i3 = node_to_welded[static_cast<size_t>(n3 - 1)];
        if (i1 == i2 || i2 == i3 || i3 == i1) {
          continue;
        }

        const gp_Pnt& p1 = world_pts[static_cast<size_t>(n1 - 1)];
        const gp_Pnt& p2 = world_pts[static_cast<size_t>(n2 - 1)];
        const gp_Pnt& p3 = world_pts[static_cast<size_t>(n3 - 1)];
        const gp_Vec tri_n = gp_Vec(p1, p2).Crossed(gp_Vec(p1, p3));

        raw_indices.push_back(i1);
        raw_indices.push_back(i2);
        raw_indices.push_back(i3);
        face_ids.push_back(static_cast<uint32_t>(f_idx - 1));

        const int nodes[3] = {n1, n2, n3};
        const uint32_t wids[3] = {i1, i2, i3};
        for (int k = 0; k < 3; ++k) {
          gp_Vec nv = has_normals ? world_norms[static_cast<size_t>(nodes[k] - 1)] : tri_n;
          if (!has_normals || !is_finite_vec3(nv.X(), nv.Y(), nv.Z()) || nv.Magnitude() < 1e-15) {
            nv = tri_n;
          } else if (nv.Dot(tri_n) < 0.0) {
            nv.Reverse();
          }
          const double mag = nv.Magnitude();
          if (mag > 1e-15 && std::isfinite(mag)) {
            nv /= mag;
            const size_t base = static_cast<size_t>(wids[k]) * 3;
            raw_normal_accum[base] += nv.X();
            raw_normal_accum[base + 1] += nv.Y();
            raw_normal_accum[base + 2] += nv.Z();
          }
        }
      }
    }

    if (raw_indices.empty()) {
      set_error("bsw_occt_tessellate: produced zero triangles");
      return nullptr;
    }

    // Compact vertices so zero unreferenced vertices remain (required for watertight fan check).
    const size_t raw_vcount = welder.positions().size() / 3;
    std::vector<int32_t> remap(raw_vcount, -1);
    std::vector<double> compact_verts;
    std::vector<double> compact_norms;
    compact_verts.reserve(raw_vcount * 3);
    compact_norms.reserve(raw_vcount * 3);

    for (uint32_t& idx : raw_indices) {
      int32_t mapped = remap[idx];
      if (mapped < 0) {
        mapped = static_cast<int32_t>(compact_verts.size() / 3);
        remap[idx] = mapped;
        const size_t base = static_cast<size_t>(idx) * 3;
        compact_verts.push_back(welder.positions()[base]);
        compact_verts.push_back(welder.positions()[base + 1]);
        compact_verts.push_back(welder.positions()[base + 2]);

        double nx = raw_normal_accum[base];
        double ny = raw_normal_accum[base + 1];
        double nz = raw_normal_accum[base + 2];
        const double mag = std::sqrt(nx * nx + ny * ny + nz * nz);
        if (mag > 1e-15 && std::isfinite(mag)) {
          nx /= mag;
          ny /= mag;
          nz /= mag;
        } else {
          nx = 0.0;
          ny = 0.0;
          nz = 1.0;
        }
        compact_norms.push_back(nx);
        compact_norms.push_back(ny);
        compact_norms.push_back(nz);
      }
      idx = static_cast<uint32_t>(mapped);
    }

    BswOcctMesh* mesh = new BswOcctMesh();
    mesh->vertices = std::move(compact_verts);
    mesh->normals = std::move(compact_norms);
    mesh->indices = std::move(raw_indices);
    mesh->face_ids = std::move(face_ids);
    mesh->face_count = static_cast<uint32_t>(face_map.Extent());
    return mesh;
  });
}

BSW_EXPORT int32_t bsw_occt_mesh_counts(const BswOcctMesh* m,
                                        uint32_t* out_verts,
                                        uint32_t* out_tris,
                                        uint32_t* out_faces) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!m) {
      set_error("bsw_occt_mesh_counts: null mesh");
      return -1;
    }
    if (out_verts) {
      *out_verts = static_cast<uint32_t>(m->vertices.size() / 3);
    }
    if (out_tris) {
      *out_tris = static_cast<uint32_t>(m->indices.size() / 3);
    }
    if (out_faces) {
      *out_faces = m->face_count;
    }
    return 0;
  });
}

BSW_EXPORT int32_t bsw_occt_mesh_copy_data(const BswOcctMesh* m,
                                           double* out_vertices_3n,
                                           double* out_normals_3n,
                                           uint32_t* out_indices_3t,
                                           uint32_t* out_face_ids_t) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!m) {
      set_error("bsw_occt_mesh_copy_data: null mesh");
      return -1;
    }
    if (out_vertices_3n && !m->vertices.empty()) {
      std::memcpy(out_vertices_3n, m->vertices.data(), m->vertices.size() * sizeof(double));
    }
    if (out_normals_3n && !m->normals.empty()) {
      std::memcpy(out_normals_3n, m->normals.data(), m->normals.size() * sizeof(double));
    }
    if (out_indices_3t && !m->indices.empty()) {
      std::memcpy(out_indices_3t, m->indices.data(), m->indices.size() * sizeof(uint32_t));
    }
    if (out_face_ids_t && !m->face_ids.empty()) {
      std::memcpy(out_face_ids_t, m->face_ids.data(), m->face_ids.size() * sizeof(uint32_t));
    }
    return 0;
  });
}

BSW_EXPORT void bsw_occt_mesh_free(BswOcctMesh* m) {
  try {
    delete m;
  } catch (...) {
  }
}

namespace {

BswOcctShape* finish_step_reader(STEPControl_Reader& reader,
                                 IFSelect_ReturnStatus status,
                                 int32_t require_closed_solid,
                                 char* out_unit_buf,
                                 size_t out_unit_cap,
                                 int32_t* out_roots) {
  if (status != IFSelect_RetDone) {
    set_error("STEPControl_Reader failed to parse STEP stream/file");
    return nullptr;
  }

  NCollection_Sequence<TCollection_AsciiString> len_units;
  NCollection_Sequence<TCollection_AsciiString> ang_units;
  NCollection_Sequence<TCollection_AsciiString> solid_ang_units;
  reader.FileUnits(len_units, ang_units, solid_ang_units);
  if (out_unit_buf && out_unit_cap > 0) {
    out_unit_buf[0] = '\0';
    if (!len_units.IsEmpty()) {
      const char* u = len_units.Value(1).ToCString();
      if (u) {
        const size_t n = std::min(std::strlen(u), out_unit_cap - 1);
        std::memcpy(out_unit_buf, u, n);
        out_unit_buf[n] = '\0';
      }
    }
  }

  const int nb_roots = reader.NbRootsForTransfer();
  if (out_roots) {
    *out_roots = nb_roots;
  }
  if (nb_roots <= 0) {
    set_error("STEP input contains zero transferable roots");
    return nullptr;
  }

  const int nb_transferred = reader.TransferRoots();
  if (nb_transferred <= 0 || reader.NbShapes() <= 0) {
    set_error("STEPControl_Reader::TransferRoots produced zero shapes");
    return nullptr;
  }

  const TopoDS_Shape shape = reader.OneShape();
  if (shape.IsNull()) {
    set_error("STEPControl_Reader::OneShape returned null shape");
    return nullptr;
  }

  if (require_closed_solid != 0) {
    std::string reason;
    if (!check_closed_solid_shape(shape, reason)) {
      set_error("STEP closed solid validation failed: " + reason);
      return nullptr;
    }
  } else {
    BRepCheck_Analyzer analyzer(shape);
    if (!analyzer.IsValid()) {
      set_error("STEP shape failed BRepCheck_Analyzer::IsValid()");
      return nullptr;
    }
  }

  return new BswOcctShape{shape};
}

bool configure_step_writer_params(const char* schema_name,
                                  const char* unit_name,
                                  DESTEP_Parameters& params) {
  params.InitFromStatic();
  params.WriteModelType = STEPControl_AsIs;

  const std::string schema = upper_ascii(schema_name);
  if (schema.empty() || schema == "AP214IS" || schema == "AP214") {
    Interface_Static::SetCVal("write.step.schema", "AP214IS");
    params.WriteSchema = DESTEP_Parameters::WriteMode_StepSchema_AP214IS;
  } else if (schema == "AP203") {
    Interface_Static::SetCVal("write.step.schema", "AP203");
    params.WriteSchema = DESTEP_Parameters::WriteMode_StepSchema_AP203;
  } else if (schema == "AP242DIS" || schema == "AP242") {
    Interface_Static::SetCVal("write.step.schema", "AP242DIS");
    params.WriteSchema = DESTEP_Parameters::WriteMode_StepSchema_AP242DIS;
  } else {
    set_error("unsupported STEP write schema: " + schema);
    return false;
  }

  const std::string unit = upper_ascii(unit_name);
  if (unit.empty() || unit == "MM") {
    Interface_Static::SetCVal("write.step.unit", "MM");
    params.WriteUnit = UnitsMethods_LengthUnit_Millimeter;
  } else if (unit == "M") {
    Interface_Static::SetCVal("write.step.unit", "M");
    params.WriteUnit = UnitsMethods_LengthUnit_Meter;
  } else if (unit == "INCH" || unit == "IN") {
    Interface_Static::SetCVal("write.step.unit", "INCH");
    params.WriteUnit = UnitsMethods_LengthUnit_Inch;
  } else {
    set_error("unsupported STEP write unit: " + unit);
    return false;
  }
  return true;
}

}  // namespace

BSW_EXPORT BswOcctShape* bsw_occt_read_step_bytes(const uint8_t* data,
                                                  size_t len,
                                                  int32_t require_closed_solid,
                                                  char* out_unit_buf,
                                                  size_t out_unit_cap,
                                                  int32_t* out_roots) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!data || len == 0) {
      set_error("bsw_occt_read_step_bytes: empty STEP buffer");
      return nullptr;
    }
    std::lock_guard<std::mutex> lock(g_step_mutex);
    Interface_Static::SetCVal("xstep.cascade.unit", "MM");
    STEPControl_Reader reader;
    std::string buf(reinterpret_cast<const char*>(data), len);
    std::istringstream iss(buf, std::ios::in | std::ios::binary);
    const IFSelect_ReturnStatus status = reader.ReadStream("memory.step", iss);
    return finish_step_reader(
        reader, status, require_closed_solid, out_unit_buf, out_unit_cap, out_roots);
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_read_step_file(const char* path,
                                                 int32_t require_closed_solid,
                                                 char* out_unit_buf,
                                                 size_t out_unit_cap,
                                                 int32_t* out_roots) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!path || path[0] == '\0') {
      set_error("bsw_occt_read_step_file: empty path");
      return nullptr;
    }
    std::lock_guard<std::mutex> lock(g_step_mutex);
    Interface_Static::SetCVal("xstep.cascade.unit", "MM");
    STEPControl_Reader reader;
    const IFSelect_ReturnStatus status = reader.ReadFile(path);
    return finish_step_reader(
        reader, status, require_closed_solid, out_unit_buf, out_unit_cap, out_roots);
  });
}

BSW_EXPORT BswOcctByteBuf* bsw_occt_write_step_bytes(const BswOcctShape* s,
                                                     const char* schema_name,
                                                     const char* unit_name) {
  return ffi_guard<BswOcctByteBuf*>(nullptr, [&]() -> BswOcctByteBuf* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_write_step_bytes: null shape");
      return nullptr;
    }
    std::lock_guard<std::mutex> lock(g_step_mutex);
    DESTEP_Parameters params;
    if (!configure_step_writer_params(schema_name, unit_name, params)) {
      return nullptr;
    }
    STEPControl_Writer writer;
    const IFSelect_ReturnStatus t_status =
        writer.Transfer(s->shape, STEPControl_AsIs, params);
    if (t_status != IFSelect_RetDone) {
      set_error("STEPControl_Writer::Transfer failed");
      return nullptr;
    }
    std::ostringstream oss(std::ios::out | std::ios::binary);
    const IFSelect_ReturnStatus w_status = writer.WriteStream(oss);
    if (w_status != IFSelect_RetDone) {
      set_error("STEPControl_Writer::WriteStream failed");
      return nullptr;
    }
    return new BswOcctByteBuf{oss.str()};
  });
}

BSW_EXPORT int32_t bsw_occt_write_step_file(const BswOcctShape* s,
                                            const char* path,
                                            const char* schema_name,
                                            const char* unit_name) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!s || s->shape.IsNull() || !path || path[0] == '\0') {
      set_error("bsw_occt_write_step_file: null shape or empty path");
      return -1;
    }
    std::lock_guard<std::mutex> lock(g_step_mutex);
    DESTEP_Parameters params;
    if (!configure_step_writer_params(schema_name, unit_name, params)) {
      return -1;
    }
    STEPControl_Writer writer;
    const IFSelect_ReturnStatus t_status =
        writer.Transfer(s->shape, STEPControl_AsIs, params);
    if (t_status != IFSelect_RetDone) {
      set_error("STEPControl_Writer::Transfer failed");
      return -1;
    }
    const IFSelect_ReturnStatus w_status = writer.Write(path);
    if (w_status != IFSelect_RetDone) {
      set_error("STEPControl_Writer::Write failed");
      return -1;
    }
    return 0;
  });
}

BSW_EXPORT const uint8_t* bsw_occt_bytes_data(const BswOcctByteBuf* b, size_t* out_len) {
  if (!b) {
    if (out_len) {
      *out_len = 0;
    }
    return nullptr;
  }
  if (out_len) {
    *out_len = b->data.size();
  }
  return reinterpret_cast<const uint8_t*>(b->data.data());
}

BSW_EXPORT void bsw_occt_bytes_free(BswOcctByteBuf* b) {
  try {
    delete b;
  } catch (...) {
  }
}
